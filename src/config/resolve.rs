//! Which controller, credentials and HTTP settings a command uses.
//! Precedence:
//! - explicit credentials/overrides: `--url`/`--user`/`--token` (all three),
//!   `--url` alone (anonymous read-only), or explicit `--profile <name>`;
//! - with a direct Jenkins target URL (positional or `--build-url`/`--job-url`/
//!   `--queue-url`/`--folder-url`) and no explicit override: match the URL
//!   against saved profiles by controller origin + path (1 match selects it;
//!   multiple matches pick default if in the set else fail ambiguously; 0
//!   matches runs anonymously without sending any profile's credentials);
//! - otherwise: default profile, then `JENKINS_URL`/`JENKINS_USER`/
//!   `JENKINS_API_TOKEN` (`JENKINS_URL` alone is anonymous read-only), then an
//!   inferred controller base URL from the target URL (anonymous read-only);
//! - timeout and retries: flag, then env var, then profile field;
//! - branch parameter: `JENKINS_BRANCH_PARAM`, then profile, then `BRANCH`;
//! - crumb: `JENKINS_USE_CRUMB` (when set at all), then profile, then on
//!   (off for anonymous runs).

use super::env::EnvSnapshot;
use super::file::{
    JenkinsConfig, LoadedConfig, ProfileConfig, TokenStorage, migrate_legacy_config_if_needed,
};
use super::paths::Paths;
use crate::auth::keychain::{Keychain, KeychainError, account_for};
use crate::error::{CliError, ErrorCode};
use crate::jenkins::urls::infer_controller_base_url;
use crate::secret::Secret;
use crate::targets::UrlFlag;
use crate::util::{
    js_trim, normalize_optional_string, normalize_url, parse_boolean_flag, parse_duration_ms,
};

const DEFAULT_BRANCH_PARAM: &str = "BRANCH";
pub const DEFAULT_FOLDER_DEPTH: u64 = 3;

/// What the command line contributes. `timeout` and `retries` are raw flag
/// values; a passed flag is validated even when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadEnvOptions {
    pub profile: Option<String>,
    pub url: Option<String>,
    pub user: Option<String>,
    pub api_token: Option<Secret>,
    /// Direct Jenkins target URL (positional or `--build-url`/`--job-url`/
    /// `--queue-url`/`--folder-url`) to infer a controller base URL from when
    /// no controller is configured.
    pub target_url: Option<(UrlFlag, String)>,
    pub confirm_protected: bool,
    pub timeout: Option<String>,
    pub retries: Option<String>,
}

/// The resolved Jenkins connection for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvConfig {
    pub jenkins_url: String,
    pub jenkins_user: String,
    /// The sentinel when `token_storage` is keychain; see `resolve_api_token`.
    pub jenkins_api_token: Secret,
    /// True when targeting a controller without credentials (read-only).
    pub anonymous: bool,
    pub profile_name: Option<String>,
    pub branch_param_default: String,
    pub use_crumb: bool,
    pub folder_depth: u64,
    /// Unset leaves the client default.
    pub timeout_ms: Option<u64>,
    /// Unset leaves the client default. Non-idempotent POSTs never retry.
    pub transport_retries: Option<u64>,
    pub token_storage: Option<TokenStorage>,
    /// The protected profile governing this controller, when writes need
    /// `--confirm-protected`.
    pub protected_profile_name: Option<String>,
    pub confirm_protected: bool,
}

/// Rejects Jenkins writes for anonymous sessions and against read-only
/// profiles unless the run passed `--confirm-protected`.
pub fn assert_protected_mutation_allowed(env: &EnvConfig) -> Result<(), CliError> {
    if env.anonymous {
        return Err(CliError::new(
            ErrorCode::CredentialsMissing,
            "Authentication is required for this command.",
            [
                "Anonymous access is read-only.",
                "Pass --url, --user, and --token together, select a profile with --profile, or run `jenkins-cli auth login`.",
            ],
        ));
    }
    if let Some(name) = &env.protected_profile_name
        && !env.confirm_protected
    {
        return Err(CliError::new(
            ErrorCode::ProfileProtected,
            format!("Profile \"{name}\" is read-only."),
            "Re-run with --confirm-protected to allow builds, cancels, creates, config changes, reruns, replays, and input approvals or aborts.",
        ));
    }
    Ok(())
}

pub fn load_env(
    loaded: Option<LoadedConfig>,
    options: &LoadEnvOptions,
    env: &EnvSnapshot,
    paths: &Paths,
) -> Result<EnvConfig, CliError> {
    let cli_url = normalize_optional_string(options.url.as_deref());
    let cli_user = normalize_optional_string(options.user.as_deref());
    let cli_token = normalize_optional_string(options.api_token.as_ref().map(Secret::expose));
    let requested_profile = normalize_optional_string(options.profile.as_deref());

    let is_anonymous_cli_url = cli_url.is_some() && cli_user.is_none() && cli_token.is_none();
    if is_anonymous_cli_url && requested_profile.is_some() {
        return Err(CliError::usage(
            "Cannot combine --profile with --url without --user and --token.",
            "Drop --profile to read --url anonymously, or pass --url, --user, and --token together.",
        ));
    }
    let provided = [&cli_url, &cli_user, &cli_token]
        .iter()
        .filter(|v| v.is_some())
        .count();
    if (provided == 1 || provided == 2) && !is_anonymous_cli_url {
        return Err(CliError::usage(
            "Incomplete Jenkins CLI credentials.",
            "Pass --url, --user, and --token together when using one-off credentials, or pass --url alone for anonymous read-only access.",
        ));
    }

    let config = migrate_legacy_config_if_needed(loaded, &paths.config_dir, &paths.config_file())
        .map(|loaded| loaded.config);

    let (jenkins_url, jenkins_user, jenkins_api_token, anonymous, profile_name, profile, protected) =
        if let (Some(url), Some(user), Some(token)) = (cli_url.as_ref(), cli_user, cli_token) {
            // One-off credentials do not bypass protection: the controller decides.
            let url = normalize_url(url)?;
            let protected = find_protected_profile_for_url(config.as_ref(), &url);
            (url, user, Secret::from(token), false, None, None, protected)
        } else if let Some(url) = cli_url {
            let url = normalize_anonymous_url(&url)?;
            (
                url,
                String::new(),
                Secret::from(String::new()),
                true,
                None,
                None,
                None,
            )
        } else if let Some(name) = requested_profile {
            let name = resolve_active_profile_name(config.as_ref(), Some(name))?
                .expect("explicit profile resolves or errors");
            let p = config
                .as_ref()
                .and_then(|c| c.profiles.get(&name))
                .expect("resolved profile exists");
            (
                normalize_url(&p.jenkins_url)?,
                p.jenkins_user.clone(),
                p.jenkins_api_token.clone(),
                false,
                Some(name.clone()),
                Some(p),
                p.protected.then_some(name),
            )
        } else if let Some((flag, raw_target)) = options
            .target_url
            .as_ref()
            .filter(|(_, raw)| !raw.trim().is_empty())
            && let Some(cfg) = config.as_ref().filter(|c| !c.profiles.is_empty())
        {
            let inferred = infer_controller_base_url(raw_target).ok_or_else(|| {
                CliError::new(
                    ErrorCode::InvalidBuildSelector,
                    format!("Invalid --{} value.", flag.as_str()),
                    "Use a plain http:// or https:// URL without credentials, query parameters, or fragments.",
                )
            })?;
            match resolve_profile_for_target_url(cfg, raw_target, &inferred)? {
                Some((name, p)) => (
                    normalize_url(&p.jenkins_url)?,
                    p.jenkins_user.clone(),
                    p.jenkins_api_token.clone(),
                    false,
                    Some(name.clone()),
                    Some(p),
                    p.protected.then_some(name),
                ),
                None => (
                    normalize_anonymous_url(&inferred)?,
                    String::new(),
                    Secret::from(String::new()),
                    true,
                    None,
                    None,
                    None,
                ),
            }
        } else if let Some(name) = resolve_active_profile_name(config.as_ref(), None)?
            && let Some(p) = config.as_ref().and_then(|c| c.profiles.get(&name))
        {
            (
                normalize_url(&p.jenkins_url)?,
                p.jenkins_user.clone(),
                p.jenkins_api_token.clone(),
                false,
                Some(name.clone()),
                Some(p),
                p.protected.then_some(name),
            )
        } else {
            let config_file = paths.config_file();
            let missing = |key: &str, what: &str| {
                CliError::new(
                    ErrorCode::CredentialsMissing,
                    format!("Missing {key}."),
                    [
                        format!("Set {key} to {what}."),
                        format!("Or add it to {}.", config_file.display()),
                    ],
                )
            };
            let required = |raw: Option<&str>, key: &str, what: &str| {
                normalize_optional_string(raw).ok_or_else(|| missing(key, what))
            };
            if let Some(url) = normalize_optional_string(env.jenkins_url.as_deref()) {
                let env_user = normalize_optional_string(env.jenkins_user.as_deref());
                let env_token =
                    normalize_optional_string(env.jenkins_api_token.as_ref().map(Secret::expose));
                if env_user.is_none() && env_token.is_none() {
                    (
                        normalize_anonymous_url(&url)?,
                        String::new(),
                        Secret::from(String::new()),
                        true,
                        None,
                        None,
                        None,
                    )
                } else {
                    let user = required(
                        env.jenkins_user.as_deref(),
                        "JENKINS_USER",
                        "your Jenkins username or service account",
                    )?;
                    let token = required(
                        env.jenkins_api_token.as_ref().map(Secret::expose),
                        "JENKINS_API_TOKEN",
                        "your Jenkins API token",
                    )?;
                    // Environment-only credentials belong to no profile and stay unrestricted.
                    (
                        normalize_url(&url)?,
                        user,
                        Secret::from(token),
                        false,
                        None,
                        None,
                        None,
                    )
                }
            } else if let Some((flag, raw_target)) = options
                .target_url
                .as_ref()
                .filter(|(_, raw)| !raw.trim().is_empty())
            {
                let inferred = infer_controller_base_url(raw_target).ok_or_else(|| {
                CliError::new(
                    ErrorCode::InvalidBuildSelector,
                    format!("Invalid --{} value.", flag.as_str()),
                    "Use a plain http:// or https:// URL without credentials, query parameters, or fragments.",
                )
            })?;
                (
                    normalize_anonymous_url(&inferred)?,
                    String::new(),
                    Secret::from(String::new()),
                    true,
                    None,
                    None,
                    None,
                )
            } else {
                return Err(missing(
                    "JENKINS_URL",
                    "your Jenkins base URL (e.g., https://jenkins.example.com)",
                ));
            }
        };

    let (timeout_ms, transport_retries) = resolve_http_settings(options, env, profile)?;
    // A set but unparsable env value still wins and falls back to the default, not the profile.
    let use_crumb = if anonymous {
        Some(false)
    } else {
        match &env.jenkins_use_crumb {
            Some(raw) => parse_boolean_flag(Some(raw)),
            None => profile.and_then(|p| p.use_crumb),
        }
    };
    Ok(EnvConfig {
        jenkins_url,
        jenkins_user,
        jenkins_api_token,
        anonymous,
        profile_name,
        branch_param_default: normalize_optional_string(env.jenkins_branch_param.as_deref())
            .or_else(|| profile.and_then(|p| p.branch_param.clone()))
            .unwrap_or_else(|| DEFAULT_BRANCH_PARAM.to_string()),
        use_crumb: use_crumb.unwrap_or(true),
        folder_depth: profile
            .and_then(|p| p.folder_depth)
            .unwrap_or(DEFAULT_FOLDER_DEPTH),
        timeout_ms,
        transport_retries,
        token_storage: profile.and_then(|p| p.token_storage),
        protected_profile_name: protected,
        confirm_protected: options.confirm_protected,
    })
}

/// The real API token: read from the OS keychain for keychain profiles, as is
/// otherwise. Commands call this on their first Jenkins request, so commands
/// served from the cache never unlock the keychain.
pub fn resolve_api_token(env: &EnvConfig, keychain: &Keychain) -> Result<String, CliError> {
    if env.token_storage != Some(TokenStorage::Keychain) {
        return Ok(env.jenkins_api_token.expose().to_string());
    }
    let profile = env.profile_name.as_deref().unwrap_or("");
    let account = account_for(profile, &env.jenkins_url)?;
    token_from_keychain(keychain.get_token(&account), keychain.label(), profile)
}

fn token_from_keychain(
    read: Result<Option<String>, KeychainError>,
    label: &str,
    profile: &str,
) -> Result<String, CliError> {
    let relogin = format!("jenkins-cli auth login --profile {profile}");
    let fallback =
        format!("Or run `{relogin} --no-keychain` to store the token in the config file.");
    match read {
        // 1.x tested the token for truthiness, so an empty one is missing too.
        Ok(Some(token)) if !token.is_empty() => Ok(token),
        Ok(_) => Err(CliError::new(
            ErrorCode::JenkinsAuthError,
            format!("No Jenkins API token found in the {label} for profile \"{profile}\"."),
            [
                format!("Run `{relogin}` to store the token again."),
                fallback,
            ],
        )),
        Err(detail) => Err(CliError::new(
            ErrorCode::JenkinsAuthError,
            format!("Unable to read the Jenkins API token from the {label}."),
            [
                detail.0,
                "Ensure your login keychain / keyring is unlocked and accessible.".to_string(),
                fallback,
            ],
        )),
    }
}

/// `--debug` when passed, else `JENKINS_DEBUG`, else the config's `debug`.
/// The config is a loader so a set `JENKINS_DEBUG` never reads the file.
pub fn debug_default(
    env: &EnvSnapshot,
    load_config: impl FnOnce() -> Result<Option<LoadedConfig>, CliError>,
) -> Result<bool, CliError> {
    if normalize_optional_string(env.jenkins_debug.as_deref()).is_some() {
        return Ok(parse_boolean_flag(env.jenkins_debug.as_deref()).unwrap_or(false));
    }
    Ok(load_config()?.and_then(|l| l.config.debug).unwrap_or(false))
}

fn resolve_active_profile_name(
    config: Option<&JenkinsConfig>,
    requested: Option<String>,
) -> Result<Option<String>, CliError> {
    let Some(config) = config else {
        return requested
            .map(|name| Err(missing_profile_error(&name, &[], true)))
            .transpose();
    };
    match requested {
        Some(name) if config.profiles.contains_key(&name) => Ok(Some(name)),
        Some(name) => {
            let available: Vec<String> = config.profiles.keys().cloned().collect();
            Err(missing_profile_error(&name, &available, true))
        }
        None => Ok(config.default_profile_name()),
    }
}

/// Rejects embedded URL userinfo so anonymous sessions never transmit Basic
/// credentials through reqwest or log unredacted secrets under `--debug`.
fn normalize_anonymous_url(raw: &str) -> Result<String, CliError> {
    let normalized = normalize_url(raw)?;
    if let Ok(parsed) = url::Url::parse(&normalized)
        && (!parsed.username().is_empty() || parsed.password().is_some())
    {
        return Err(CliError::usage(
            "Anonymous Jenkins URLs cannot contain embedded credentials.",
            "Remove the username and password from the URL, or pass --url, --user, and --token separately.",
        ));
    }
    Ok(normalized)
}

/// Finds the saved profile whose controller origin + context path contains
/// `raw_target`. Most-specific context path wins; when multiple profiles share
/// the same controller, the default profile wins if it is among them, else an
/// ambiguity error names the candidates so the caller passes `--profile`.
fn resolve_profile_for_target_url<'a>(
    config: &'a JenkinsConfig,
    raw_target: &str,
    inferred_base: &str,
) -> Result<Option<(String, &'a ProfileConfig)>, CliError> {
    let Ok(target) = url::Url::parse(raw_target.trim()) else {
        return Ok(None);
    };
    let target_path = target.path().trim_end_matches('/');
    let mut best_len: Option<usize> = None;
    let mut matches: Vec<(&String, &'a ProfileConfig)> = Vec::new();
    for (name, profile) in &config.profiles {
        let Ok(controller_raw) = normalize_url(&profile.jenkins_url) else {
            continue;
        };
        let Ok(controller) = url::Url::parse(&controller_raw) else {
            continue;
        };
        if target.origin() != controller.origin() {
            continue;
        }
        let controller_path = controller.path().trim_end_matches('/');
        let inside = controller_path.is_empty()
            || target_path == controller_path
            || target_path
                .strip_prefix(controller_path)
                .is_some_and(|rest| rest.starts_with('/'));
        if !inside {
            continue;
        }
        let len = controller_path.len();
        match best_len {
            Some(best) if len < best => continue,
            Some(best) if len > best => {
                best_len = Some(len);
                matches.clear();
            }
            None => best_len = Some(len),
            _ => {}
        }
        matches.push((name, profile));
    }
    match matches.as_slice() {
        [] => Ok(None),
        [(name, profile)] => Ok(Some(((*name).clone(), *profile))),
        _ => {
            if let Some(default_name) = config.default_profile_name()
                && let Some((name, profile)) = matches.iter().find(|(n, _)| **n == default_name)
            {
                return Ok(Some(((*name).clone(), *profile)));
            }
            let names: Vec<&str> = matches.iter().map(|(n, _)| n.as_str()).collect();
            Err(CliError::usage(
                format!(
                    "Multiple profiles match {inferred_base}: {}.",
                    names.join(", ")
                ),
                "Pass --profile <name> to choose which credentials to use.",
            ))
        }
    }
}

/// The first protected profile, in file order, whose controller is this URL.
fn find_protected_profile_for_url(
    config: Option<&JenkinsConfig>,
    normalized_url: &str,
) -> Option<String> {
    config?
        .profiles
        .iter()
        .find(|(_, p)| {
            p.protected && normalize_url(&p.jenkins_url).ok().as_deref() == Some(normalized_url)
        })
        .map(|(name, _)| name.clone())
}

/// Flag, then env var, then profile. A passed flag is validated even when
/// empty; an empty env var means unset.
fn resolve_http_settings(
    options: &LoadEnvOptions,
    env: &EnvSnapshot,
    profile: Option<&ProfileConfig>,
) -> Result<(Option<u64>, Option<u64>), CliError> {
    let resolve = |flag: &Option<String>,
                   flag_name: &str,
                   env_val: &Option<String>,
                   env_key: &str,
                   fallback: Option<u64>,
                   parse: fn(&str, &str) -> Result<u64, CliError>|
     -> Result<Option<u64>, CliError> {
        if let Some(v) = flag {
            return parse(v, flag_name).map(Some);
        }
        if let Some(v) = normalize_optional_string(env_val.as_deref()) {
            return parse(&v, env_key).map(Some);
        }
        Ok(fallback)
    };
    Ok((
        resolve(
            &options.timeout,
            "--timeout",
            &env.jenkins_timeout_ms,
            "JENKINS_TIMEOUT_MS",
            profile.and_then(|p| p.timeout_ms),
            parse_timeout_ms,
        )?,
        resolve(
            &options.retries,
            "--retries",
            &env.jenkins_retries,
            "JENKINS_RETRIES",
            profile.and_then(|p| p.retries),
            parse_retries,
        )?,
    ))
}

fn parse_timeout_ms(value: &str, label: &str) -> Result<u64, CliError> {
    let timeout_ms = parse_duration_ms(value, label)?;
    // The request timer treats 0 as "no deadline", so a hung controller would block forever.
    if timeout_ms == 0 {
        return Err(CliError::usage(
            format!("Invalid {label} value \"{value}\"."),
            "Use a timeout greater than 0ms (e.g. 30s).",
        ));
    }
    Ok(timeout_ms)
}

fn parse_retries(value: &str, label: &str) -> Result<u64, CliError> {
    let trimmed = js_trim(value);
    (!trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()))
        .then(|| trimmed.parse().ok())
        .flatten()
        .ok_or_else(|| {
            CliError::usage(
                format!("Invalid {label} value \"{value}\"."),
                "Use a whole number of retries, 0 or more (e.g. 3).",
            )
        })
}

pub(crate) fn missing_profile_error(
    requested: &str,
    available: &[String],
    include_list_hint: bool,
) -> CliError {
    let mut hints = Vec::new();
    if include_list_hint {
        hints.push("Run `jenkins-cli auth list` to view profiles.".to_string());
    }
    hints.push(if available.is_empty() {
        "No profiles are configured yet. Run `jenkins-cli auth login --profile <name>`.".to_string()
    } else {
        format!("Available profiles: {}.", available.join(", "))
    });
    CliError::new(
        ErrorCode::ProfileNotFound,
        format!("Profile \"{requested}\" was not found."),
        hints,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::env::Platform;
    use crate::config::file::read_config;
    use std::fs;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: Paths,
    }

    fn fixture(config: Option<&str>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let env = EnvSnapshot {
            jenkins_cli_config_dir: Some(dir.path().display().to_string()),
            ..EnvSnapshot::default()
        };
        let paths = Paths::resolve(&env, Platform::current());
        if let Some(config) = config {
            fs::write(paths.config_file(), config).unwrap();
        }
        Fixture { _dir: dir, paths }
    }

    const TWO_PROFILES: &str = r#"{
      "version": 2,
      "profiles": {
        "work": {"jenkinsUrl": "https://work.example.com/", "jenkinsUser": "w", "jenkinsApiToken": "wt",
                 "branchParam": "GIT_BRANCH", "useCrumb": false, "timeoutMs": 5000, "retries": 4, "folderDepth": 2},
        "prod": {"jenkinsUrl": "https://prod.example.com", "jenkinsUser": "p", "jenkinsApiToken": "pt", "protected": true}
      },
      "defaultProfile": "work"
    }"#;

    fn load(
        fixture: &Fixture,
        options: &LoadEnvOptions,
        env: &EnvSnapshot,
    ) -> Result<EnvConfig, CliError> {
        let loaded = read_config(&fixture.paths.config_file()).unwrap();
        load_env(loaded, options, env, &fixture.paths)
    }

    fn snapshot() -> EnvSnapshot {
        EnvSnapshot {
            jenkins_url: Some("https://env.example.com".to_string()),
            jenkins_user: Some("e".to_string()),
            jenkins_api_token: Some("et".into()),
            ..EnvSnapshot::default()
        }
    }

    #[test]
    fn credential_sources_in_precedence_order() {
        let with_profiles = fixture(Some(TWO_PROFILES));
        let no_config = fixture(None);
        let one_off = LoadEnvOptions {
            url: Some("https://flag.example.com/".to_string()),
            user: Some("f".to_string()),
            api_token: Some("ft".into()),
            ..LoadEnvOptions::default()
        };
        let pick_prod = LoadEnvOptions {
            profile: Some(" prod ".to_string()),
            ..LoadEnvOptions::default()
        };
        // (fixture, options, expected url, expected user, expected profile)
        let cases: [(&Fixture, &LoadEnvOptions, &str, &str, Option<&str>); 4] = [
            (
                &with_profiles,
                &one_off,
                "https://flag.example.com",
                "f",
                None,
            ),
            (
                &with_profiles,
                &pick_prod,
                "https://prod.example.com",
                "p",
                Some("prod"),
            ),
            (
                &with_profiles,
                &LoadEnvOptions::default(),
                "https://work.example.com",
                "w",
                Some("work"),
            ),
            (
                &no_config,
                &LoadEnvOptions::default(),
                "https://env.example.com",
                "e",
                None,
            ),
        ];
        for (fixture, options, url, user, profile) in cases {
            let env = load(fixture, options, &snapshot()).unwrap();
            assert_eq!(env.jenkins_url, url);
            assert_eq!(env.jenkins_user, user);
            assert_eq!(env.profile_name.as_deref(), profile);
        }
    }

    #[test]
    fn partial_one_off_credentials_are_rejected() {
        let fixture = fixture(None);
        for options in [
            LoadEnvOptions {
                url: Some("https://x".to_string()),
                user: Some("u".to_string()),
                ..LoadEnvOptions::default()
            },
            LoadEnvOptions {
                url: Some("https://x".to_string()),
                api_token: Some("t".into()),
                ..LoadEnvOptions::default()
            },
            LoadEnvOptions {
                user: Some("u".to_string()),
                ..LoadEnvOptions::default()
            },
            LoadEnvOptions {
                user: Some("u".to_string()),
                api_token: Some("t".into()),
                ..LoadEnvOptions::default()
            },
        ] {
            let error = load(&fixture, &options, &snapshot()).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidUsage);
            assert_eq!(error.message, "Incomplete Jenkins CLI credentials.");
        }
    }

    #[test]
    fn anonymous_read_modes_and_mutation_rejection() {
        let with_profiles = fixture(Some(TWO_PROFILES));
        let empty = fixture(None);

        // --url alone overrides any saved profile or env credentials and runs anonymously.
        let url_only = LoadEnvOptions {
            url: Some("https://public.example.com/".to_string()),
            ..LoadEnvOptions::default()
        };
        let env = load(&with_profiles, &url_only, &snapshot()).unwrap();
        assert_eq!(env.jenkins_url, "https://public.example.com");
        assert!(env.anonymous);
        assert!(env.jenkins_user.is_empty());
        assert!(!env.use_crumb);
        assert_eq!(env.profile_name, None);
        assert_eq!(
            assert_protected_mutation_allowed(&env).unwrap_err().code,
            ErrorCode::CredentialsMissing
        );

        // Combining --profile with anonymous --url is rejected.
        let url_and_profile = LoadEnvOptions {
            url: Some("https://public.example.com".to_string()),
            profile: Some("work".to_string()),
            ..LoadEnvOptions::default()
        };
        assert_eq!(
            load(&with_profiles, &url_and_profile, &EnvSnapshot::default())
                .unwrap_err()
                .code,
            ErrorCode::InvalidUsage
        );

        // JENKINS_URL alone in env runs anonymously when no profiles exist.
        let env_url_only = EnvSnapshot {
            jenkins_url: Some("https://env-public.example.com/".to_string()),
            ..EnvSnapshot::default()
        };
        let env = load(&empty, &LoadEnvOptions::default(), &env_url_only).unwrap();
        assert_eq!(env.jenkins_url, "https://env-public.example.com");
        assert!(env.anonymous);

        // Target URL inference works when no controller is configured.
        let inferred_opts = LoadEnvOptions {
            target_url: Some((
                UrlFlag::BuildUrl,
                "https://ci.example.com/jenkins/job/team/job/api/42/".to_string(),
            )),
            ..LoadEnvOptions::default()
        };
        let inferred = load(&empty, &inferred_opts, &EnvSnapshot::default()).unwrap();
        assert_eq!(inferred.jenkins_url, "https://ci.example.com/jenkins");
        assert!(inferred.anonymous);

        // With saved profiles, an unmatched target_url runs anonymously without leaking profile creds.
        let unmatched = load(&with_profiles, &inferred_opts, &EnvSnapshot::default()).unwrap();
        assert_eq!(unmatched.jenkins_url, "https://ci.example.com/jenkins");
        assert!(unmatched.anonymous);
        assert_eq!(unmatched.profile_name, None);

        // With saved profiles, a target_url matching a non-default profile auto-selects it (preserving protection).
        let prod_target = LoadEnvOptions {
            target_url: Some((
                UrlFlag::BuildUrl,
                "https://prod.example.com/job/api/42/".to_string(),
            )),
            ..LoadEnvOptions::default()
        };
        let matched = load(&with_profiles, &prod_target, &EnvSnapshot::default()).unwrap();
        assert_eq!(matched.jenkins_url, "https://prod.example.com");
        assert!(!matched.anonymous);
        assert_eq!(matched.profile_name.as_deref(), Some("prod"));
        assert_eq!(matched.protected_profile_name.as_deref(), Some("prod"));

        // Explicit --profile stays pinned and does not switch to another profile or anonymous.
        let pinned_profile = LoadEnvOptions {
            profile: Some("work".to_string()),
            target_url: prod_target.target_url.clone(),
            ..LoadEnvOptions::default()
        };
        let pinned = load(&with_profiles, &pinned_profile, &EnvSnapshot::default()).unwrap();
        assert_eq!(pinned.profile_name.as_deref(), Some("work"));
        assert_eq!(pinned.jenkins_url, "https://work.example.com");

        // Multiple non-default profiles for the same controller fail unambiguously.
        let multi_same_host = fixture(Some(
            r#"{
              "version": 2,
              "defaultProfile": "work",
              "profiles": {
                "work": {"jenkinsUrl": "https://work.example.com", "jenkinsUser": "w", "jenkinsApiToken": "wt"},
                "staging-admin": {"jenkinsUrl": "https://staging.example.com", "jenkinsUser": "sa", "jenkinsApiToken": "sat"},
                "staging-ro": {"jenkinsUrl": "https://staging.example.com", "jenkinsUser": "sr", "jenkinsApiToken": "srt"}
              }
            }"#,
        ));
        let staging_target = LoadEnvOptions {
            target_url: Some((
                UrlFlag::JobUrl,
                "https://staging.example.com/job/api/".to_string(),
            )),
            ..LoadEnvOptions::default()
        };
        let ambig = load(&multi_same_host, &staging_target, &EnvSnapshot::default()).unwrap_err();
        assert_eq!(ambig.code, ErrorCode::InvalidUsage);
        assert!(ambig.message.contains("staging-admin"), "{}", ambig.message);
        assert!(ambig.message.contains("staging-ro"), "{}", ambig.message);

        // Multiple profiles on the default controller pick the default profile.
        let multi_default_host = fixture(Some(
            r#"{
              "version": 2,
              "defaultProfile": "work",
              "profiles": {
                "work": {"jenkinsUrl": "https://work.example.com", "jenkinsUser": "w", "jenkinsApiToken": "wt"},
                "work-ro": {"jenkinsUrl": "https://work.example.com", "jenkinsUser": "r", "jenkinsApiToken": "rt"}
              }
            }"#,
        ));
        let work_target = LoadEnvOptions {
            target_url: Some((
                UrlFlag::JobUrl,
                "https://work.example.com/job/api/".to_string(),
            )),
            ..LoadEnvOptions::default()
        };
        let resolved_default =
            load(&multi_default_host, &work_target, &EnvSnapshot::default()).unwrap();
        assert_eq!(resolved_default.profile_name.as_deref(), Some("work"));

        // Embedded credentials in anonymous --url or JENKINS_URL are rejected.
        let embedded_cli = LoadEnvOptions {
            url: Some("https://u:p@public.example.com".to_string()),
            ..LoadEnvOptions::default()
        };
        assert_eq!(
            load(&empty, &embedded_cli, &EnvSnapshot::default())
                .unwrap_err()
                .code,
            ErrorCode::InvalidUsage
        );
        let embedded_env = EnvSnapshot {
            jenkins_url: Some("https://u:p@public.example.com".to_string()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            load(&empty, &LoadEnvOptions::default(), &embedded_env)
                .unwrap_err()
                .code,
            ErrorCode::InvalidUsage
        );

        // Malformed target_url with no configured controller reports InvalidBuildSelector.
        let bad_target = LoadEnvOptions {
            target_url: Some((UrlFlag::BuildUrl, "not-a-url".to_string())),
            ..LoadEnvOptions::default()
        };
        let err = load(&empty, &bad_target, &EnvSnapshot::default()).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidBuildSelector);
        assert_eq!(err.message, "Invalid --build-url value.");
    }

    #[test]
    fn one_off_url_of_a_protected_profile_stays_protected() {
        let fixture = fixture(Some(TWO_PROFILES));
        let options = LoadEnvOptions {
            url: Some("https://PROD.example.com/".to_string()),
            user: Some("f".to_string()),
            api_token: Some("ft".into()),
            ..LoadEnvOptions::default()
        };
        let env = load(&fixture, &options, &EnvSnapshot::default()).unwrap();
        assert_eq!(env.protected_profile_name.as_deref(), Some("prod"));
        assert_eq!(
            assert_protected_mutation_allowed(&env).unwrap_err().code,
            ErrorCode::ProfileProtected
        );
        let confirmed = EnvConfig {
            confirm_protected: true,
            ..env
        };
        assert_eq!(assert_protected_mutation_allowed(&confirmed), Ok(()));
    }

    #[test]
    fn settings_flag_beats_env_beats_profile() {
        let fixture = fixture(Some(TWO_PROFILES));
        let profile_only = load(
            &fixture,
            &LoadEnvOptions::default(),
            &EnvSnapshot::default(),
        )
        .unwrap();
        assert_eq!(profile_only.timeout_ms, Some(5000));
        assert_eq!(profile_only.transport_retries, Some(4));
        assert_eq!(profile_only.branch_param_default, "GIT_BRANCH");
        assert!(!profile_only.use_crumb);
        assert_eq!(profile_only.folder_depth, 2);

        let env = EnvSnapshot {
            jenkins_timeout_ms: Some("2s".to_string()),
            jenkins_retries: Some(" ".to_string()),
            jenkins_branch_param: Some("ENV_BRANCH".to_string()),
            jenkins_use_crumb: Some("".to_string()),
            ..EnvSnapshot::default()
        };
        let from_env = load(&fixture, &LoadEnvOptions::default(), &env).unwrap();
        assert_eq!(from_env.timeout_ms, Some(2000));
        assert_eq!(
            from_env.transport_retries,
            Some(4),
            "a blank env var means unset"
        );
        assert_eq!(from_env.branch_param_default, "ENV_BRANCH");
        assert!(
            from_env.use_crumb,
            "a set but empty JENKINS_USE_CRUMB beats the profile and means on"
        );

        let flags = LoadEnvOptions {
            timeout: Some("1m".to_string()),
            retries: Some("0".to_string()),
            ..LoadEnvOptions::default()
        };
        let from_flags = load(&fixture, &flags, &env).unwrap();
        assert_eq!(from_flags.timeout_ms, Some(60_000));
        assert_eq!(from_flags.transport_retries, Some(0));

        for (timeout, retries, message) in [
            (Some(""), None, "Missing --timeout."),
            (Some("0"), None, "Invalid --timeout value \"0\"."),
            (None, Some("-1"), "Invalid --retries value \"-1\"."),
        ] {
            let options = LoadEnvOptions {
                timeout: timeout.map(str::to_string),
                retries: retries.map(str::to_string),
                ..LoadEnvOptions::default()
            };
            assert_eq!(load(&fixture, &options, &env).unwrap_err().message, message);
        }
    }

    #[test]
    fn missing_credentials_and_profiles_are_reported() {
        let empty = fixture(None);
        let error = load(&empty, &LoadEnvOptions::default(), &EnvSnapshot::default()).unwrap_err();
        assert_eq!(error.code, ErrorCode::CredentialsMissing);
        assert_eq!(error.message, "Missing JENKINS_URL.");

        let with_profiles = fixture(Some(TWO_PROFILES));
        let options = LoadEnvOptions {
            profile: Some("nope".to_string()),
            ..LoadEnvOptions::default()
        };
        let error = load(&with_profiles, &options, &EnvSnapshot::default()).unwrap_err();
        assert_eq!(error.code, ErrorCode::ProfileNotFound);
        assert_eq!(error.hints[1], "Available profiles: work, prod.");
    }

    #[test]
    fn debug_default_prefers_env_without_reading_config() {
        let env = EnvSnapshot {
            jenkins_debug: Some("1".to_string()),
            ..EnvSnapshot::default()
        };
        assert_eq!(debug_default(&env, || panic!("config read")), Ok(true));
        let fixture = fixture(Some(r#"{"profiles": {}, "debug": true}"#));
        let read = || read_config(&fixture.paths.config_file());
        assert_eq!(debug_default(&EnvSnapshot::default(), read), Ok(true));
    }

    #[test]
    fn keychain_profiles_resolve_their_token_from_the_store() {
        let env = EnvConfig {
            jenkins_url: "https://ci.example.com".to_string(),
            jenkins_user: "u".to_string(),
            jenkins_api_token: "@keychain".into(),
            anonymous: false,
            profile_name: Some("work".to_string()),
            branch_param_default: "BRANCH".to_string(),
            use_crumb: true,
            folder_depth: 3,
            timeout_ms: None,
            transport_retries: None,
            token_storage: Some(TokenStorage::Keychain),
            protected_profile_name: None,
            confirm_protected: false,
        };
        let error = resolve_api_token(&env, &Keychain::disabled()).unwrap_err();
        assert_eq!(error.code, ErrorCode::JenkinsAuthError);
        // jenkins-pipelines.test.ts asserts this text under JENKINS_CLI_KEYRING_BACKEND=null.
        assert!(
            error.message.starts_with("No Jenkins API token found"),
            "{}",
            error.message
        );
        let plaintext = EnvConfig {
            token_storage: None,
            ..env
        };
        assert_eq!(
            resolve_api_token(&plaintext, &Keychain::disabled()).unwrap(),
            "@keychain"
        );
    }

    #[test]
    fn an_empty_keychain_token_is_reported_as_missing() {
        let error =
            token_from_keychain(Ok(Some(String::new())), "macOS Keychain", "work").unwrap_err();
        assert_eq!(
            error.message,
            "No Jenkins API token found in the macOS Keychain for profile \"work\"."
        );
        assert_eq!(
            token_from_keychain(Ok(Some("t".to_string())), "macOS Keychain", "work"),
            Ok("t".to_string())
        );
    }
}
