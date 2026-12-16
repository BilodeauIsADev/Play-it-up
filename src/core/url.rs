//! URL normalization for provider-supplied URLs (many omit the scheme).

const SCHEMES: [&str; 7] = ["http:", "https:", "data:", "blob:", "file:", "ftp:", "ftps:"];

/// Empty → None; known scheme → unchanged; `//host` → `http://host`; otherwise prefix `http://`.
pub fn normalize_url(input: &str) -> Option<String> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    let has_scheme = SCHEMES
        .iter()
        .any(|s| t.get(..s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s)));
    if has_scheme {
        return Some(t.to_string());
    }
    if t.starts_with("//") {
        return Some(format!("http:{t}"));
    }
    Some(format!("http://{}", t.trim_start_matches('/')))
}

/// Xtream server address as typed by the user: scheme added, trailing slashes removed.
pub fn normalize_server_url(input: &str) -> String {
    normalize_url(input).unwrap_or_default().trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(normalize_url("  "), None);
        assert_eq!(normalize_url("HTTPS://a.b/x").as_deref(), Some("HTTPS://a.b/x"));
        assert_eq!(normalize_url("data:image/png;base64,AA").as_deref(), Some("data:image/png;base64,AA"));
        assert_eq!(normalize_url("//cdn.x/logo.png").as_deref(), Some("http://cdn.x/logo.png"));
        assert_eq!(normalize_url("host.example:8080/l.png").as_deref(), Some("http://host.example:8080/l.png"));
        assert_eq!(normalize_url("/x").as_deref(), Some("http://x"));
        assert_eq!(normalize_server_url("host:8080///"), "http://host:8080");
        assert_eq!(normalize_server_url(""), "");
    }
}
