//! Job URL helpers, plus the JS URI component codecs 1.x encoded and decoded
//! job names with.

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
