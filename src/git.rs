//! Local git checkout inspection and remote URL normalisation.
//!
//! Reads `.git/HEAD` and `.git/config` directly on the fast path and falls back
//! to the `git` binary for complex configs so we never link libgit2; any
//! missing binary or non-checkout directory returns `None` and leaves commands
//! with their non-git behaviour.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use indexmap::IndexMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemote {
    pub name: String,
    /// Lowercase `host/owner/repo`, or a normalized local path for `file:` /
    /// filesystem remotes.
    pub normalized: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitContext {
    /// Current branch name, or `None` on a detached or unborn HEAD.
    pub branch: Option<String>,
    /// Ordered: the branch's tracking remote, then `upstream`, then `origin`,
    /// then remaining remotes.
    pub remotes: Vec<GitRemote>,
    /// Directory relative to the repo root (`services/payments/` or `""`).
    pub prefix: String,
}

impl GitContext {
    /// Non-empty path segments of `prefix` from shallowest to deepest.
    pub fn module_segments(&self) -> Vec<&str> {
        self.prefix
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect()
    }

    /// Primary key for per-repo state, using the highest-priority remote.
    pub fn primary_repo_key(&self) -> Option<&str> {
        self.remotes
            .first()
            .map(|remote| remote.normalized.as_str())
    }
}

/// Inspects the current working directory.
pub fn detect() -> Option<GitContext> {
    detect_in(Path::new("."))
}

/// Inspects `dir` for git branch, ordered remotes and repo-relative prefix.
pub fn detect_in(dir: &Path) -> Option<GitContext> {
    if has_git_env_override() {
        return detect_in_via_git(dir);
    }
    match try_detect_in_fast(dir) {
        FastDetect::Found(ctx) => Some(ctx),
        FastDetect::NotAGitRepo => None,
        FastDetect::Fallback => detect_in_via_git(dir),
    }
}

enum FastDetect {
    Found(GitContext),
    NotAGitRepo,
    Fallback,
}

fn has_git_env_override() -> bool {
    const VARS: [&str; 10] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ];
    VARS.iter().any(|k| std::env::var_os(k).is_some())
}

fn try_detect_in_fast(dir: &Path) -> FastDetect {
    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return FastDetect::Fallback;
        };
        if dir == Path::new(".") {
            cwd
        } else {
            cwd.join(dir)
        }
    };
    let Ok(abs) = abs.canonicalize() else {
        return FastDetect::Fallback;
    };

    let mut worktree_root = None;
    for ancestor in abs.ancestors() {
        if ancestor.join(".git").exists() {
            worktree_root = Some(ancestor);
            break;
        }
        // Stop at a bare repository rather than climbing into an unrelated
        // ancestor `.git` (e.g. a dotfiles repo at `$HOME/.git`).
        if is_bare_git_dir(ancestor) {
            return FastDetect::NotAGitRepo;
        }
    }
    let Some(worktree_root) = worktree_root else {
        return FastDetect::NotAGitRepo;
    };

    let rel = abs.strip_prefix(worktree_root).unwrap_or(Path::new(""));
    let mut prefix_parts = Vec::new();
    for (idx, comp) in rel.components().enumerate() {
        let std::path::Component::Normal(seg) = comp else {
            return FastDetect::Fallback;
        };
        let Some(s) = seg.to_str() else {
            return FastDetect::Fallback;
        };
        if idx == 0 && s == ".git" {
            return FastDetect::NotAGitRepo;
        }
        prefix_parts.push(s);
    }
    let prefix = if prefix_parts.is_empty() {
        String::new()
    } else {
        format!("{}/", prefix_parts.join("/"))
    };

    let dot_git = worktree_root.join(".git");
    let (git_dir, common_dir) = match resolve_git_dirs(&dot_git, worktree_root) {
        Some(dirs) => dirs,
        None => return FastDetect::Fallback,
    };

    if git_dir.join("config.worktree").exists() || common_dir.join("reftable").exists() {
        return FastDetect::Fallback;
    }

    if external_git_config_needs_fallback() {
        return FastDetect::Fallback;
    }

    let Ok(config_text) = fs::read_to_string(common_dir.join("config")) else {
        return FastDetect::Fallback;
    };
    let Some(parsed_cfg) = parse_git_config_fast(&config_text) else {
        return FastDetect::Fallback;
    };
    if parsed_cfg.bare {
        return FastDetect::NotAGitRepo;
    }

    let Ok(head_text) = fs::read_to_string(git_dir.join("HEAD")) else {
        return FastDetect::Fallback;
    };
    let head = head_text.trim();
    let branch = if let Some(branch_name) = head.strip_prefix("ref: refs/heads/") {
        if branch_name.is_empty() {
            return FastDetect::Fallback;
        }
        if branch_ref_exists(&git_dir, &common_dir, branch_name) {
            Some(branch_name.to_string())
        } else {
            // Unborn HEAD: `git rev-parse --abbrev-ref HEAD` fails, so branch is None.
            None
        }
    } else if head.starts_with("ref:") {
        return FastDetect::Fallback;
    } else {
        // Detached HEAD (commit SHA).
        None
    };

    let tracking = branch
        .as_deref()
        .and_then(|b| parsed_cfg.branch_remotes.get(b))
        .map(String::as_str);

    let mut remotes = order_remotes(parsed_cfg.remotes, tracking);
    // `git remote -v` lists remotes alphabetically before our priority rules
    // (tracking, upstream, origin, then remaining). Match that tie-break.
    remotes.sort_by(|a, b| {
        remote_priority(&a.name, tracking)
            .cmp(&remote_priority(&b.name, tracking))
            .then_with(|| a.name.cmp(&b.name))
    });
    FastDetect::Found(GitContext {
        branch,
        remotes,
        prefix,
    })
}

fn is_bare_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// Joins a POSIX-style relative path from `.git` / `commondir` onto `base`,
/// resolving `.` and `..` so Windows `\\?\` verbatim paths stay normalized.
fn join_git_path(base: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    let mut out = base.to_path_buf();
    for segment in raw.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

fn resolve_git_dirs(dot_git: &Path, worktree_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let meta = fs::metadata(dot_git).ok()?;
    if meta.is_dir() {
        return Some((dot_git.to_path_buf(), dot_git.to_path_buf()));
    }
    if !meta.is_file() {
        return None;
    }
    let text = fs::read_to_string(dot_git).ok()?;
    let raw = text.trim().strip_prefix("gitdir:")?.trim();
    let git_dir = join_git_path(worktree_root, raw);
    if !git_dir.is_dir() {
        return None;
    }
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => join_git_path(&git_dir, rel.trim()),
        Err(_) => git_dir.clone(),
    };
    common_dir.is_dir().then_some((git_dir, common_dir))
}

fn branch_ref_exists(git_dir: &Path, common_dir: &Path, branch: &str) -> bool {
    let rel = format!("refs/heads/{branch}");
    if common_dir.join(&rel).is_file() || git_dir.join(&rel).is_file() {
        return true;
    }
    let Ok(packed) = fs::read_to_string(common_dir.join("packed-refs")) else {
        return false;
    };
    packed.lines().any(|line| {
        !line.starts_with('#')
            && !line.starts_with('^')
            && line.split_once(' ').is_some_and(|(_, r)| r.trim() == rel)
    })
}

/// Checks if global or system gitconfig defines `insteadOf`, `[remote]`, or
/// `[include]` directives that could change `git remote -v` output.
fn external_git_config_needs_fallback() -> bool {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(8);
    #[cfg(unix)]
    candidates.push(PathBuf::from("/etc/gitconfig"));
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/etc/gitconfig"));
        candidates.push(PathBuf::from("/usr/local/etc/gitconfig"));
    }
    #[cfg(windows)]
    {
        if let Some(pd) = std::env::var_os("PROGRAMDATA")
            && !pd.is_empty()
        {
            candidates.push(PathBuf::from(pd).join("Git").join("config"));
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var)
                && !pf.is_empty()
            {
                candidates.push(PathBuf::from(pf).join("Git").join("etc").join("gitconfig"));
            }
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        candidates.push(PathBuf::from(xdg).join("git").join("config"));
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        && !home.is_empty()
    {
        let home = PathBuf::from(home);
        candidates.push(home.join(".gitconfig"));
        candidates.push(home.join(".config").join("git").join("config"));
    }
    for path in candidates {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let lower = text.to_ascii_lowercase();
        if lower.contains("insteadof")
            || lower.contains("[remote")
            || lower.contains("[include")
            || lower.contains("[branch")
        {
            return true;
        }
    }
    false
}

struct ParsedGitConfig {
    bare: bool,
    remotes: IndexMap<String, (String, bool)>,
    branch_remotes: HashMap<String, String>,
}

enum ConfigSection<'a> {
    Other,
    Core,
    Remote(&'a str),
    Branch(&'a str),
}

fn parse_git_config_fast(text: &str) -> Option<ParsedGitConfig> {
    let mut section = ConfigSection::Other;
    let mut bare = false;
    let mut remotes: IndexMap<String, (String, bool)> = IndexMap::new();
    let mut branch_remotes: HashMap<String, String> = HashMap::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.ends_with('\\') {
            // Line continuations are rare; defer to `git` to avoid subtle escaping bugs.
            return None;
        }
        if let Some(header) = line.strip_prefix('[') {
            let inner = parse_section_header(header)?;
            let lower = inner.to_ascii_lowercase();
            if is_section_prefix(&lower, "include")
                || lower.starts_with("includeif")
                || is_section_prefix(&lower, "url")
            {
                return None;
            }
            if lower == "core" {
                section = ConfigSection::Core;
            } else if is_section_prefix(&lower, "remote") {
                let name = parse_subsection(inner, "remote")?;
                section = ConfigSection::Remote(name);
            } else if is_section_prefix(&lower, "branch") {
                let name = parse_subsection(inner, "branch")?;
                section = ConfigSection::Branch(name);
            } else {
                section = ConfigSection::Other;
            }
            continue;
        }

        let Some((key_raw, val_raw)) = line.split_once('=') else {
            // Valueless keys in git config are boolean `true`.
            if matches!(section, ConfigSection::Core) {
                let key = line.split(['#', ';']).next().unwrap_or(line).trim();
                if key.eq_ignore_ascii_case("bare") {
                    bare = true;
                } else if key.eq_ignore_ascii_case("worktree") {
                    return None;
                }
            }
            continue;
        };
        let key = key_raw.trim();
        let val = strip_git_config_value(val_raw)?;
        match section {
            ConfigSection::Core if key.eq_ignore_ascii_case("bare") => {
                bare = parse_git_bool(val)?;
            }
            ConfigSection::Core if key.eq_ignore_ascii_case("worktree") => {
                return None;
            }
            ConfigSection::Remote(name)
                if key.eq_ignore_ascii_case("url") || key.eq_ignore_ascii_case("pushurl") =>
            {
                let is_fetch = key.eq_ignore_ascii_case("url");
                if let Some(normalized) = (!name.is_empty())
                    .then(|| normalize_remote_url(val))
                    .flatten()
                {
                    match remotes.get_mut(name) {
                        Some(entry) if !entry.1 && is_fetch => *entry = (normalized, true),
                        Some(_) => {}
                        None => {
                            remotes.insert(name.to_string(), (normalized, is_fetch));
                        }
                    }
                }
            }
            ConfigSection::Branch(name)
                if key.eq_ignore_ascii_case("remote") && !val.is_empty() =>
            {
                branch_remotes.insert(name.to_string(), val.to_string());
            }
            _ => {}
        }
    }

    Some(ParsedGitConfig {
        bare,
        remotes,
        branch_remotes,
    })
}

/// Parses `[...]` header text after the opening `[`. Returns `None` if an
/// inline assignment follows `]` or quotes/escapes are complex so the caller
/// falls back to `git`.
fn parse_section_header(after_open: &str) -> Option<&str> {
    let bytes = after_open.as_bytes();
    let mut in_quotes = false;
    let mut close = None;
    for (i, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if b == b'\\' {
                return None;
            }
            if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b']' {
            close = Some(i);
            break;
        }
    }
    let close = close?;
    let (inner, rest) = after_open.split_at_checked(close)?;
    let trailing = rest.strip_prefix(']')?.trim();
    if !trailing.is_empty() && !trailing.starts_with('#') && !trailing.starts_with(';') {
        // Inline `key = value` on the same line as `[section]`: defer to `git`.
        return None;
    }
    Some(inner.trim())
}

fn is_section_prefix(lower_inner: &str, kind: &str) -> bool {
    lower_inner
        .strip_prefix(kind)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '.', '"']))
}

fn parse_git_bool(val: &str) -> Option<bool> {
    if val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
        || val.eq_ignore_ascii_case("on")
        || val == "1"
    {
        Some(true)
    } else if val.is_empty()
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
        || val.eq_ignore_ascii_case("off")
        || val == "0"
    {
        Some(false)
    } else {
        None
    }
}

fn parse_subsection<'a>(inner: &'a str, kind: &str) -> Option<&'a str> {
    let rest = strip_ascii_prefix(inner, kind.as_bytes())?;
    let first = rest.as_bytes().first().copied()?;
    if !first.is_ascii_whitespace() {
        return None;
    }
    let quoted = rest.trim();
    let body = quoted.strip_prefix('"')?.strip_suffix('"')?;
    if body.contains('\\') || body.contains('"') {
        return None;
    }
    Some(body)
}

fn strip_git_config_value(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.contains('"') || trimmed.contains('\\') {
        return None;
    }
    let without_comment = trimmed
        .split(['#', ';'])
        .next()
        .unwrap_or(trimmed)
        .trim_end();
    Some(without_comment)
}

fn detect_in_via_git(dir: &Path) -> Option<GitContext> {
    let rev = run_git(
        dir,
        &["rev-parse", "--is-inside-work-tree", "--show-prefix"],
    )?;
    let mut lines = rev.lines();
    if lines.next()?.trim() != "true" {
        return None;
    }
    let prefix = lines.next().unwrap_or_default().trim().to_string();
    let branch = run_git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|out| out.trim().to_string())
        .filter(|name| !name.is_empty() && name != "HEAD");
    let tracking = branch.as_deref().and_then(|b| {
        run_git(dir, &["config", "--get", &format!("branch.{b}.remote")])
            .map(|out| out.trim().to_string())
            .filter(|n| !n.is_empty())
    });
    let remote_output = run_git(dir, &["remote", "-v"]).unwrap_or_default();
    Some(GitContext {
        branch,
        remotes: parse_and_order_remotes(&remote_output, tracking.as_deref()),
        prefix,
    })
}

fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

pub fn parse_and_order_remotes(output: &str, tracking_remote: Option<&str>) -> Vec<GitRemote> {
    let mut by_name: IndexMap<String, (String, bool)> = IndexMap::new();
    for line in output.lines() {
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let (name, rest) = (name.trim(), rest.trim());
        let (url, is_fetch) = rest
            .strip_suffix(" (fetch)")
            .map(|u| (u.trim(), true))
            .or_else(|| rest.strip_suffix(" (push)").map(|u| (u.trim(), false)))
            .unwrap_or((rest, true));
        let Some(normalized) = (!name.is_empty())
            .then(|| normalize_remote_url(url))
            .flatten()
        else {
            continue;
        };
        match by_name.get_mut(name) {
            Some(entry) if !entry.1 && is_fetch => *entry = (normalized, true),
            Some(_) => {}
            None => {
                by_name.insert(name.to_string(), (normalized, is_fetch));
            }
        }
    }
    order_remotes(by_name, tracking_remote)
}

fn remote_priority(name: &str, tracking_remote: Option<&str>) -> u8 {
    match name {
        n if tracking_remote == Some(n) => 0,
        "upstream" => 1,
        "origin" => 2,
        _ => 3,
    }
}

fn order_remotes(
    by_name: IndexMap<String, (String, bool)>,
    tracking_remote: Option<&str>,
) -> Vec<GitRemote> {
    let mut remotes: Vec<GitRemote> = by_name
        .into_iter()
        .map(|(name, (normalized, _))| GitRemote { name, normalized })
        .collect();
    remotes.sort_by_key(|r| remote_priority(&r.name, tracking_remote));
    remotes
}

pub fn normalize_remote_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = strip_ascii_prefix(trimmed, b"file:") {
        let path = if let Some(after) = strip_ascii_prefix(rest, b"//localhost") {
            if after.starts_with('/') { after } else { rest }
        } else {
            rest.strip_prefix("//").unwrap_or(rest)
        };
        let decoded = crate::jenkins::urls::decode_uri_component(path);
        return normalize_local_path(decoded.as_deref().unwrap_or(path));
    }
    if trimmed.contains("://") {
        let parsed = url::Url::parse(trimmed).ok()?;
        let host = parsed.host_str()?.trim().to_lowercase();
        let path = clean_path(parsed.path(), true);
        return (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}"));
    }
    if trimmed.starts_with('\\') || is_local_normalized_remote(trimmed) {
        return normalize_local_path(trimmed);
    }
    if let Some((left, right)) = trimmed.split_once(':')
        && !left.contains(['/', '\\'])
    {
        let host = left
            .rsplit_once('@')
            .map_or(left, |(_, h)| h)
            .trim()
            .to_lowercase();
        let path = clean_path(right, true);
        return (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}"));
    }
    // Relative filesystem remote: prefix `./` so it stays classified as local.
    let local = normalize_local_path(trimmed)?;
    Some(if is_local_normalized_remote(&local) {
        local
    } else {
        format!("./{local}")
    })
}

fn strip_ascii_prefix<'a>(value: &'a str, prefix: &[u8]) -> Option<&'a str> {
    let (head, tail) = value.split_at_checked(prefix.len())?;
    head.as_bytes().eq_ignore_ascii_case(prefix).then_some(tail)
}

fn is_windows_drive_path(value: &str) -> bool {
    matches!(value.as_bytes(), [a, b':', b'/' | b'\\', ..] if a.is_ascii_alphabetic())
}

pub fn is_local_normalized_remote(normalized: &str) -> bool {
    ["/", "./", "../", "~/"]
        .iter()
        .any(|p| normalized.starts_with(p))
        || is_windows_drive_path(normalized)
}

fn clean_path(raw: &str, trim_leading_slash: bool) -> String {
    let lower = raw.replace('\\', "/").to_lowercase();
    let s = if trim_leading_slash {
        lower.trim_start_matches('/')
    } else {
        lower.as_str()
    };
    let s = s.trim_end_matches('/');
    s.strip_suffix(".git")
        .unwrap_or(s)
        .trim_end_matches('/')
        .to_string()
}

fn normalize_local_path(raw: &str) -> Option<String> {
    let mut path = clean_path(raw, false);
    if let Some(after) = path.strip_prefix('/')
        && is_windows_drive_path(after)
    {
        path = after.to_string();
    }
    (!path.is_empty()).then_some(path)
}

pub fn remote_owner_repo(normalized: &str) -> Option<&str> {
    if is_local_normalized_remote(normalized) {
        return None;
    }
    let (host, path) = normalized.split_once('/')?;
    (!host.is_empty() && path.contains('/')).then_some(path)
}

pub fn is_ssh_alias_host(normalized: &str) -> bool {
    !is_local_normalized_remote(normalized)
        && normalized
            .split_once('/')
            .is_some_and(|(h, _)| !h.is_empty() && !h.contains('.'))
}

pub fn remote_repo_name(normalized: &str) -> Option<&str> {
    normalized.rsplit('/').next().filter(|s| !s.is_empty())
}

pub fn display_repo(normalized: &str) -> &str {
    remote_owner_repo(normalized)
        .or_else(|| remote_repo_name(normalized))
        .unwrap_or(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_remotes_across_schemes_ports_case_and_paths() {
        let cases = [
            (
                "https://github.com/Acme/Payments.git",
                Some("github.com/acme/payments"),
            ),
            (
                "https://user:secret@GitHub.com:8443/Acme/Payments.git/",
                Some("github.com/acme/payments"),
            ),
            (
                "http://gitlab.internal:8080/Team/Sub/Service.git///",
                Some("gitlab.internal/team/sub/service"),
            ),
            (
                "ssh://git@github.com:22/Acme/Payments.git",
                Some("github.com/acme/payments"),
            ),
            (
                "git://github.com/Acme/Payments",
                Some("github.com/acme/payments"),
            ),
            (
                "git@github.com:Acme/Payments.git",
                Some("github.com/acme/payments"),
            ),
            (
                "github-work:Acme/Payments.git",
                Some("github-work/acme/payments"),
            ),
            (
                "git@github-work:Acme/Payments/",
                Some("github-work/acme/payments"),
            ),
            (
                "file:/run/jenkins-cli-integration/demo-app.git/",
                Some("/run/jenkins-cli-integration/demo-app"),
            ),
            (
                "file:///run/jenkins-cli-integration/demo-app.git/",
                Some("/run/jenkins-cli-integration/demo-app"),
            ),
            (
                "file://localhost/run/jenkins-cli-integration/demo-app.git",
                Some("/run/jenkins-cli-integration/demo-app"),
            ),
            (
                "/run/jenkins-cli-integration/demo-app.git",
                Some("/run/jenkins-cli-integration/demo-app"),
            ),
            ("file:///C:/Repos/Demo.git/", Some("c:/repos/demo")),
            (r"C:\Repos\Demo.git", Some("c:/repos/demo")),
            // Non-ASCII characters across prefix boundaries must not panic.
            ("/tmpé/repo.git", Some("/tmpé/repo")),
            ("file:/aaaaaaaaaé/repo.git", Some("/aaaaaaaaaé/repo")),
            // File-URI percent escapes match their literal filesystem remote.
            ("file:///srv/my%20app.git", Some("/srv/my app")),
            ("/srv/my app.git", Some("/srv/my app")),
            // Relative filesystem remotes stay local instead of looking like host/owner/repo.
            ("mirrors/acme/app.git", Some("./mirrors/acme/app")),
            ("./mirrors/acme/app.git", Some("./mirrors/acme/app")),
            ("   ", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                normalize_remote_url(raw).as_deref(),
                expected,
                "raw={raw:?}"
            );
        }
    }

    #[test]
    fn host_alias_and_repo_name_helpers_distinguish_hosted_from_local_paths() {
        assert_eq!(
            remote_owner_repo("github-work/acme/payments"),
            Some("acme/payments")
        );
        assert_eq!(
            remote_owner_repo("github.com/acme/payments"),
            Some("acme/payments")
        );
        assert_eq!(
            remote_owner_repo("/run/jenkins-cli-integration/demo-app"),
            None
        );
        assert_eq!(remote_owner_repo("c:/repos/demo"), None);
        assert_eq!(remote_owner_repo("./mirrors/acme/app"), None);
        assert_eq!(remote_owner_repo("github.com/solo"), None);
        assert!(is_ssh_alias_host("github-work/acme/payments"));
        assert!(!is_ssh_alias_host("github.com/acme/payments"));
        assert!(!is_ssh_alias_host("./mirrors/acme/app"));

        assert_eq!(
            remote_repo_name("github.com/acme/payments"),
            Some("payments")
        );
        assert_eq!(
            remote_repo_name("/run/jenkins-cli-integration/demo-app"),
            Some("demo-app")
        );
        assert_eq!(display_repo("github.com/acme/payments"), "acme/payments");
        assert_eq!(
            display_repo("/run/jenkins-cli-integration/demo-app"),
            "demo-app"
        );
    }

    #[test]
    fn remote_ordering_prefers_tracking_then_upstream_then_origin_then_rest() {
        let output = "\
mirror\thttps://mirror.example/acme/app.git (fetch)
mirror\thttps://mirror.example/acme/app.git (push)
origin\tgit@github.com:fork/app.git (fetch)
origin\tgit@github.com:fork/app.git (push)
upstream\thttps://github.com/acme/app.git (fetch)
fork2\thttps://github.com/other/app.git (push)
";
        let ordered = parse_and_order_remotes(output, Some("fork2"));
        let names: Vec<&str> = ordered.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["fork2", "upstream", "origin", "mirror"]);

        let without_tracking = parse_and_order_remotes(output, None);
        let names: Vec<&str> = without_tracking.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["upstream", "origin", "mirror", "fork2"]);
    }

    #[test]
    fn detects_branch_remotes_prefix_and_detached_head_in_a_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&status.stderr)
            );
        };
        run(&["init", "--initial-branch=main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        std::fs::create_dir_all(dir.path().join("services/payments")).unwrap();
        std::fs::write(dir.path().join("services/payments/README.md"), "hi\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
        run(&["remote", "add", "origin", "git@github.com:fork/app.git"]);
        run(&[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ]);
        run(&["config", "branch.main.remote", "origin"]);

        let ctx = detect_in(&dir.path().join("services/payments")).unwrap();
        assert_eq!(ctx.branch.as_deref(), Some("main"));
        assert_eq!(ctx.prefix, "services/payments/");
        assert_eq!(ctx.module_segments(), ["services", "payments"]);
        assert_eq!(ctx.remotes[0].name, "origin");
        assert_eq!(ctx.remotes[1].name, "upstream");

        run(&["checkout", "--detach", "HEAD"]);
        let detached = detect_in(dir.path()).unwrap();
        assert_eq!(detached.branch, None);
        assert_eq!(detached.prefix, "");
        // Without a branch, tracking remote does not apply so upstream beats origin.
        assert_eq!(detached.remotes[0].name, "upstream");

        let non_git = tempfile::tempdir().unwrap();
        assert_eq!(detect_in(non_git.path()), None);
    }

    #[test]
    fn fast_git_detect_matches_git_cli_across_worktrees_unborn_and_includes() {
        let dir = tempfile::tempdir().unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&status.stderr)
            );
        };
        run(dir.path(), &["init", "--initial-branch=main"]);
        run(dir.path(), &["config", "user.name", "Test"]);
        run(
            dir.path(),
            &["config", "user.email", "test@example.invalid"],
        );
        run(
            dir.path(),
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        run(dir.path(), &["config", "branch.main.remote", "origin"]);

        // Unborn HEAD (no commits yet): fast path and git CLI must agree.
        assert_eq!(detect_in(dir.path()), detect_in_via_git(dir.path()));
        assert_eq!(detect_in(dir.path()).unwrap().branch, None);

        // Inside .git/: neither is a work tree.
        assert_eq!(detect_in(&dir.path().join(".git")), None);

        // Born branch + nested subdir + worktree.
        std::fs::create_dir_all(dir.path().join("services/api")).unwrap();
        std::fs::write(dir.path().join("services/api/README.md"), "hi\n").unwrap();
        run(dir.path(), &["add", "."]);
        run(dir.path(), &["commit", "-m", "init"]);
        assert_eq!(
            detect_in(&dir.path().join("services/api")),
            detect_in_via_git(&dir.path().join("services/api"))
        );

        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("wt-feature");
        run(
            dir.path(),
            &[
                "worktree",
                "add",
                "-b",
                "feature/fast",
                wt.to_str().unwrap(),
            ],
        );
        assert_eq!(detect_in(&wt), detect_in_via_git(&wt));
        assert_eq!(
            detect_in(&wt).unwrap().branch.as_deref(),
            Some("feature/fast")
        );

        // [include] triggers fallback to git CLI and still returns the right remote.
        let extra = dir.path().join("extra.gitconfig");
        std::fs::write(
            &extra,
            "[remote \"extra\"]\n\turl = https://git.example/team/extra.git\n",
        )
        .unwrap();
        run(
            dir.path(),
            &["config", "include.path", extra.to_str().unwrap()],
        );
        let with_include = detect_in(dir.path()).unwrap();
        assert_eq!(with_include, detect_in_via_git(dir.path()).unwrap());
        assert!(with_include.remotes.iter().any(|r| r.name == "extra"));
    }

    #[test]
    fn fast_git_detect_handles_alphabetical_remotes_bare_repos_and_complex_config() {
        let dir = tempfile::tempdir().unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&status.stderr)
            );
        };
        run(dir.path(), &["init", "--initial-branch=main"]);
        run(dir.path(), &["config", "user.name", "Test"]);
        run(
            dir.path(),
            &["config", "user.email", "test@example.invalid"],
        );
        std::fs::write(dir.path().join("README.md"), "hi\n").unwrap();
        run(dir.path(), &["add", "."]);
        run(dir.path(), &["commit", "-m", "init"]);
        // Define zeta before alpha: both fast path and git CLI must return alpha before zeta.
        run(
            dir.path(),
            &["remote", "add", "zeta", "https://github.com/acme/zeta.git"],
        );
        run(
            dir.path(),
            &[
                "remote",
                "add",
                "alpha",
                "https://github.com/acme/alpha.git",
            ],
        );
        assert_eq!(detect_in(dir.path()), detect_in_via_git(dir.path()));
        let names: Vec<String> = detect_in(dir.path())
            .unwrap()
            .remotes
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["alpha", "zeta"]);

        // Bare repo inside an ancestor git repo must return None, not the parent repo.
        let bare = dir.path().join("mirrors/app.git");
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "--bare"]);
        assert_eq!(detect_in(&bare), None);
        assert_eq!(detect_in(&bare), detect_in_via_git(&bare));

        // Legacy dot-section syntax, trailing comments with `]`, and core.worktree fall back cleanly.
        assert!(
            parse_git_config_fast("[remote.origin]\n\turl = https://github.com/a/b.git\n")
                .is_none()
        );
        assert!(parse_git_config_fast("[branch \"a\\\"b\"]\n\tremote = origin\n").is_none());
        assert!(parse_git_config_fast("[core]\n\tworktree = ../actual\n").is_none());
        assert!(
            parse_git_config_fast("[remote \"origin\"] url = https://github.com/a/b.git\n")
                .is_none()
        );
        let with_comment = parse_git_config_fast(
            "[remote \"origin\"] # [mirror]\n\turl = https://github.com/a/b.git\n",
        )
        .unwrap();
        assert!(with_comment.remotes.contains_key("origin"));
        assert!(parse_git_config_fast("[core]\n\tbare\n").unwrap().bare);
        assert!(
            parse_git_config_fast("[core]\n\tbare = yes\n")
                .unwrap()
                .bare
        );
    }
}
