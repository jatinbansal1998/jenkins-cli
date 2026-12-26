//! Job URL helpers, plus the JS URI component codecs 1.x encoded and decoded
//! job names with.

/// Kind of Jenkins resource URL recognized from its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JenkinsUrlKind {
    Job,
    Build,
    Queue,
}

/// True when `value` (trimmed) starts with `http://` or `https://`
/// (case-insensitive).
pub fn looks_like_http_url(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
}

/// Classifies a plain HTTP(S) Jenkins resource URL from its path:
/// - `.../queue/item/<digits>` -> [`JenkinsUrlKind::Queue`]
/// - `.../job/<name>(/job/<name>)*/<digits>` -> [`JenkinsUrlKind::Build`]
/// - `.../job/<name>(/job/<name>)*` -> [`JenkinsUrlKind::Job`]
///
/// Rejects malformed URLs, non-HTTP(S) schemes, embedded credentials, query
/// parameters, fragments, empty interior path segments, and non-resource paths.
pub fn classify_jenkins_url(raw: &str) -> Option<JenkinsUrlKind> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }

    let trimmed_path = parsed.path().trim_matches('/');
    if trimmed_path.is_empty() {
        return None;
    }
    let segs: Vec<&str> = trimmed_path.split('/').collect();
    if segs.iter().any(|seg| seg.is_empty()) {
        return None;
    }

    // `.../queue/item/<digits>` (prefix must not enter `/job/`).
    if segs.len() >= 3
        && segs[segs.len() - 3] == "queue"
        && segs[segs.len() - 2] == "item"
        && is_ascii_digits(segs[segs.len() - 1])
        && !segs[..segs.len() - 3].contains(&"job")
    {
        return Some(JenkinsUrlKind::Queue);
    }

    // `.../job/<name>(/job/<name>)*` or `.../job/<name>(/job/<name>)*/<digits>`
    // Step over `/view/<name>` pairs so view names like `queue` or `job` are
    // not treated as resource markers.
    let mut prefix_cursor = 0usize;
    let mut first_job = None;
    while prefix_cursor < segs.len() {
        if segs[prefix_cursor] == "view" && prefix_cursor + 1 < segs.len() {
            prefix_cursor += 2;
            continue;
        }
        if segs[prefix_cursor] == "queue" {
            return None;
        }
        if segs[prefix_cursor] == "job" {
            first_job = Some(prefix_cursor);
            break;
        }
        prefix_cursor += 1;
    }
    let first_job = first_job?;
    let mut cursor = first_job;
    let mut job_count = 0usize;
    while cursor + 1 < segs.len() && segs[cursor] == "job" {
        job_count += 1;
        cursor += 2;
    }
    if job_count == 0 {
        return None;
    }
    match &segs[cursor..] {
        [] => Some(JenkinsUrlKind::Job),
        [last] if is_ascii_digits(last) => Some(JenkinsUrlKind::Build),
        _ => None,
    }
}

fn is_ascii_digits(segment: &str) -> bool {
    !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit())
}

/// Strips `/view/<name>` pairs that appear before the first `/job/` segment
/// (e.g. `/jenkins/view/All/job/api/42` -> `/jenkins/job/api/42`) so
/// browser-copied view URLs match Jenkins' canonical job URLs in queue and
/// running-build comparisons.
pub fn strip_view_prefix_before_job(path: &str) -> String {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.iter().any(|s| s.is_empty()) {
        return path.trim_end_matches('/').to_string();
    }
    let mut out = Vec::with_capacity(segs.len());
    let mut i = 0usize;
    let mut stripped_any = false;
    while i < segs.len() {
        if segs[i] == "view" && i + 1 < segs.len() {
            stripped_any = true;
            i += 2;
            continue;
        }
        if segs[i] == "job" {
            if !stripped_any {
                return path.trim_end_matches('/').to_string();
            }
            out.extend_from_slice(&segs[i..]);
            return format!("/{}", out.join("/"));
        }
        out.push(segs[i]);
        i += 1;
    }
    path.trim_end_matches('/').to_string()
}

pub fn normalize_job_url(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

pub fn canonical_job_url(value: &str) -> String {
    format!("{}/", normalize_job_url(value))
}

pub fn normalize_optional_job_url(value: Option<&str>) -> Option<String> {
    Some(normalize_job_url(value?)).filter(|s| !s.is_empty())
}

pub fn job_url_key(value: Option<&str>) -> Option<String> {
    normalize_optional_job_url(value).map(|url| url.to_lowercase())
}

pub fn are_same_job_urls(left: Option<&str>, right: Option<&str>) -> bool {
    job_url_key(left).is_some_and(|l| Some(l) == job_url_key(right))
}

/// Item full name (`folder/job`) from segments after each `/job/`.
pub fn job_url_to_full_name(job_url: &str) -> Option<String> {
    let parsed = url::Url::parse(job_url).ok()?;
    let segs: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
    let mut names = Vec::new();
    let mut i = 0;
    while i + 1 < segs.len() {
        if segs[i] == "job" {
            names.push(decode_uri_component(segs[i + 1])?);
            i += 1;
        }
        i += 1;
    }
    (!names.is_empty()).then(|| names.join("/"))
}

/// Build URL minus its last path segment.
pub fn job_url_from_build_url(build_url: Option<&str>) -> Option<String> {
    let parsed = url::Url::parse(&normalize_optional_job_url(build_url)?).ok()?;
    let job_path = parsed.path().trim_end_matches('/').rsplit_once('/')?.0;
    (!job_path.is_empty()).then(|| normalize_job_url(&format!("{}{job_path}", origin(&parsed))))
}

/// Infers a Jenkins controller base URL (scheme, host, port, and any context
/// prefix before `/job/`, `/queue/`, or `/view/.../job/`) from a direct job,
/// build, or queue URL. Rejects non-HTTP(S) URLs and URLs carrying embedded
/// credentials, query parameters, or fragments.
pub fn infer_controller_base_url(target_url: &str) -> Option<String> {
    let parsed = url::Url::parse(target_url.trim()).ok()?;
    let has_query = parsed.query().is_some_and(|q| !q.is_empty());
    let has_fragment = parsed.fragment().is_some_and(|f| !f.is_empty());
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || has_query
        || has_fragment
    {
        return None;
    }
    let path = parsed.path();
    let view_job_boundary = path
        .find("/view/")
        .filter(|&idx| path.get(idx..).is_some_and(|rest| rest.contains("/job/")));
    let boundary = [path.find("/job/"), path.find("/queue/"), view_job_boundary]
        .into_iter()
        .flatten()
        .min();
    let prefix = boundary
        .and_then(|idx| path.get(..idx))
        .unwrap_or("")
        .trim_end_matches('/');
    Some(format!("{}{prefix}", origin(&parsed)))
}

pub(crate) fn origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// Rebases a Jenkins-advertised job, build, or queue URL onto the user's
/// selected `base_url` when Jenkins' configured root URL uses another host,
/// port, or context prefix (e.g. reverse proxy, SSH tunnel, Docker port map).
pub fn rebase_controller_url(base_url: &str, raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(base) = url::Url::parse(&canonical_job_url(base_url)) else {
        return trimmed.to_string();
    };
    let Ok(parsed) = base.join(trimmed) else {
        return trimmed.to_string();
    };
    if origin(&parsed) == origin(&base) && parsed.path().starts_with(base.path()) {
        return parsed.into();
    }
    let path = parsed.path();
    let rel = path
        .find("/job/")
        .or_else(|| path.find("/queue/"))
        .and_then(|idx| path.get(idx + 1..));
    let Some(rel) = rel else {
        return parsed.into();
    };
    let mut rebased = format!("{}{}", base.as_str(), rel);
    if let Some(query) = parsed.query() {
        rebased.push('?');
        rebased.push_str(query);
    }
    rebased
}

/// JS `encodeURIComponent`: leaves `A-Za-z0-9-_.!~*'()` unencoded.
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JS `decodeURIComponent`; `None` on malformed escapes or invalid UTF-8.
pub fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = value.get(i + 1..i + 3)?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jenkins_resource_urls_are_classified_unambiguously() {
        // Build URLs (root, nested folders, context prefix, view, numeric job name, no trailing slash).
        for build_url in [
            "https://jenkins.opensearch.org/job/gradle-check/91389/",
            "https://jenkins.opensearch.org/job/gradle-check/91389",
            "https://ci.example.com/job/team/job/api/42/",
            "https://ci.example.com/jenkins/job/team/job/api/42/",
            "https://ci.example.com/ci/sub/job/api/42",
            "https://ci.example.com/jenkins/view/All/job/api/42/",
            "https://ci.example.com/view/queue/job/api/42/",
            "https://ci.example.com/view/job/job/api/42/",
            "https://ci.example.com/job/42/1/",
            "https://ci.example.com/job/team/job/42/99/",
            "https://ci.example.com/job/job/5/",
            "https://ci.example.com/job/queue/job/item/42/",
            "http://localhost:8080/job/folder/job/feature%252Ffoo/12/",
        ] {
            assert_eq!(
                classify_jenkins_url(build_url),
                Some(JenkinsUrlKind::Build),
                "{build_url}"
            );
        }

        // Job URLs (including jobs literally named with digits or `job`).
        for job_url in [
            "https://jenkins.opensearch.org/job/gradle-check/",
            "https://jenkins.opensearch.org/job/gradle-check",
            "https://ci.example.com/job/team/job/api/",
            "https://ci.example.com/jenkins/job/team/job/api",
            "https://ci.example.com/jenkins/view/All/job/api/",
            "https://ci.example.com/job/42/",
            "https://ci.example.com/job/42",
            "https://ci.example.com/job/team/job/42/",
            "https://ci.example.com/job/job/",
            "https://ci.example.com/job/api///",
        ] {
            assert_eq!(
                classify_jenkins_url(job_url),
                Some(JenkinsUrlKind::Job),
                "{job_url}"
            );
        }

        // Queue URLs (root and context-prefixed).
        for queue_url in [
            "https://ci.example.com/queue/item/9/",
            "https://ci.example.com/queue/item/9",
            "https://ci.example.com/jenkins/queue/item/42/",
            "https://ci.example.com/ci/sub/queue/item/123/",
        ] {
            assert_eq!(
                classify_jenkins_url(queue_url),
                Some(JenkinsUrlKind::Queue),
                "{queue_url}"
            );
        }

        // Non-resource, subpage, or malformed URLs are rejected.
        for bad in [
            "https://ci.example.com/",
            "https://ci.example.com",
            "https://ci.example.com/view/All/",
            "https://ci.example.com/job/",
            "https://ci.example.com/job/api/job/",
            "https://ci.example.com/job//42/",
            "https://ci.example.com/job/api/42/console",
            "https://ci.example.com/job/api/lastBuild/",
            "https://ci.example.com/queue/item/",
            "https://ci.example.com/queue/item/abc/",
            "https://ci.example.com/queue/item/42/api/json",
            "https://ci.example.com/job/api/queue/item/42/",
            "https://ci.example.com/queue/job/api/",
            "https://ci.example.com/job/api/42/?x=1",
            "https://ci.example.com/job/api/42/?",
            "https://ci.example.com/job/api/42/#frag",
            "https://ci.example.com/job/api/42/#",
            "https://user:pass@ci.example.com/job/api/42/",
            "ftp://ci.example.com/job/api/42/",
            "https://",
            "http://not a url",
            "api",
        ] {
            assert_eq!(classify_jenkins_url(bad), None, "{bad}");
        }

        assert!(looks_like_http_url("https://ci.example.com/job/api/"));
        assert!(looks_like_http_url("  HTTP://ci.example.com/job/api/"));
        assert!(!looks_like_http_url("api"));
        assert!(!looks_like_http_url("ftp://ci.example.com/job/api/"));
        assert!(!looks_like_http_url("日本語"));

        assert_eq!(
            strip_view_prefix_before_job("/view/All/job/api/"),
            "/job/api"
        );
        assert_eq!(
            strip_view_prefix_before_job("/jenkins/view/All/job/api/42/"),
            "/jenkins/job/api/42"
        );
        assert_eq!(
            strip_view_prefix_before_job("/view/queue/job/api/42/"),
            "/job/api/42"
        );
        assert_eq!(
            strip_view_prefix_before_job("/view/job/job/api/"),
            "/job/api"
        );
        assert_eq!(
            strip_view_prefix_before_job("/view/Outer/view/Inner/job/api/"),
            "/job/api"
        );
        assert_eq!(
            strip_view_prefix_before_job("/jenkins/job/team/job/view/42/"),
            "/jenkins/job/team/job/view/42"
        );
        assert_eq!(strip_view_prefix_before_job("/view/All/"), "/view/All");
    }

    #[test]
    fn job_urls_compare_without_case_or_slashes() {
        assert_eq!(
            canonical_job_url(" https://ci/job/a// "),
            "https://ci/job/a/"
        );
        assert!(are_same_job_urls(
            Some("https://CI/job/A/"),
            Some("https://ci/job/a")
        ));
        assert!(!are_same_job_urls(None, None));
    }

    #[test]
    fn full_names_come_from_job_segments() {
        assert_eq!(
            job_url_to_full_name("https://ci/prefix/job/team/job/api%20v2/").as_deref(),
            Some("team/api v2")
        );
        assert_eq!(job_url_to_full_name("https://ci/view/all/"), None);
        assert_eq!(job_url_to_full_name("https://ci/job/%E0%A4%A/"), None);
    }

    #[test]
    fn build_urls_map_to_their_job() {
        assert_eq!(
            job_url_from_build_url(Some("https://ci:8443/job/a/12/")).as_deref(),
            Some("https://ci:8443/job/a")
        );
        assert_eq!(job_url_from_build_url(Some("https://ci/12")), None);
    }

    #[test]
    fn controller_base_url_is_inferred_from_target_urls() {
        assert_eq!(
            infer_controller_base_url("https://jenkins.opensearch.org/job/gradle-check/91389/")
                .as_deref(),
            Some("https://jenkins.opensearch.org")
        );
        assert_eq!(
            infer_controller_base_url("https://ci.example.com/jenkins/job/team/job/api/42/")
                .as_deref(),
            Some("https://ci.example.com/jenkins")
        );
        assert_eq!(
            infer_controller_base_url("https://ci.example.com/ci/sub/queue/item/9/").as_deref(),
            Some("https://ci.example.com/ci/sub")
        );
        assert_eq!(
            infer_controller_base_url("https://ci.example.com/jenkins/view/All/job/api/42/")
                .as_deref(),
            Some("https://ci.example.com/jenkins")
        );
        assert_eq!(
            infer_controller_base_url("https://ci.example.com:8443/job/api/").as_deref(),
            Some("https://ci.example.com:8443")
        );
        assert_eq!(
            infer_controller_base_url("https://ci.example.com/other/path").as_deref(),
            Some("https://ci.example.com")
        );
        for bad in [
            "not-a-url",
            "ftp://ci.example.com/job/api/1/",
            "https://user:pass@ci.example.com/job/api/1/",
            "https://ci.example.com/job/api/1/?x=1",
            "https://ci.example.com/job/api/1/#frag",
        ] {
            assert_eq!(infer_controller_base_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn rebase_controller_url_rewrites_advertised_root_onto_selected_base() {
        assert_eq!(
            rebase_controller_url(
                "http://127.0.0.1:50015/jenkins",
                "http://127.0.0.1:8080/jenkins/job/team/job/feature%252Finfer/42/",
            ),
            "http://127.0.0.1:50015/jenkins/job/team/job/feature%252Finfer/42/"
        );
        assert_eq!(
            rebase_controller_url("https://proxy.example/ci", "http://internal:8080/job/api/",),
            "https://proxy.example/ci/job/api/"
        );
        assert_eq!(
            rebase_controller_url(
                "http://127.0.0.1:50015/jenkins",
                "https://other.example/other/queue/item/9/",
            ),
            "http://127.0.0.1:50015/jenkins/queue/item/9/"
        );
        assert_eq!(
            rebase_controller_url(
                "https://ci.example/jenkins",
                "https://ci.example/jenkins/job/api/",
            ),
            "https://ci.example/jenkins/job/api/"
        );
        assert_eq!(
            rebase_controller_url("https://ci.example/jenkins", "/other/path"),
            "https://ci.example/other/path"
        );
    }

    #[test]
    fn uri_components_round_trip_like_js() {
        assert_eq!(encode_uri_component("a b/ü(1)"), "a%20b%2F%C3%BC(1)");
        assert_eq!(
            decode_uri_component("a%20b%2F%C3%BC").as_deref(),
            Some("a b/ü")
        );
        assert_eq!(decode_uri_component("%zz"), None);
        assert_eq!(decode_uri_component("%+A"), None);
    }
}
