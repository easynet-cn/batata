//! Request identity resolution anchored to upstream Nacos 3.3.1.
//!
//! - `RequestUtil.getSrcUserName(request)`: authenticated identity ID first,
//!   falling back to the `username` request parameter (query or form body)
//!   when auth is disabled.
//! - `WebUtils.getRemoteIp(request)`: first `X-Forwarded-For` segment, then
//!   `X-Real-IP`, then the socket peer address.

use actix_web::{HttpMessage, HttpRequest};

pub(crate) fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

fn header_value<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Resolve the source IP using upstream `WebUtils.getRemoteIp` precedence.
///
/// Actix's `realip_remote_addr` also understands RFC 7239 `Forwarded`, so it
/// stays as the final fallback after the two upstream headers.
pub(crate) fn request_src_ip(req: &HttpRequest) -> String {
    if let Some(first) = header_value(req, "X-Forwarded-For")
        .and_then(|xff| xff.split(',').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return first.to_owned();
    }
    if let Some(real_ip) = header_value(req, "X-Real-IP") {
        return real_ip.to_owned();
    }
    req.connection_info()
        .realip_remote_addr()
        .unwrap_or("unknown")
        .to_owned()
}

/// Resolve the source user from authenticated identity, else the `username`
/// query/form parameter (upstream `RequestUtil.getSrcUserName`).
pub(crate) fn request_src_user(req: &HttpRequest, body: &[u8]) -> String {
    if let Some(identity) = req.extensions().get::<batata_common::IdentityContext>()
        && !is_blank(&identity.username)
    {
        return identity.username.clone();
    }
    request_username_parameter(req, body).unwrap_or_default()
}

/// Upstream `ConfigControllerV3#publishConfig`: an explicit non-blank
/// `srcUser` wins; otherwise fall back to `RequestUtil.getSrcUserName`.
pub(crate) fn resolve_src_user(req: &HttpRequest, body: &[u8], supplied: Option<&str>) -> String {
    match supplied {
        Some(value) if !is_blank(value) => value.to_owned(),
        _ => request_src_user(req, body),
    }
}

/// Read the first `username` parameter from query string or form body,
/// matching `HttpServletRequest.getParameter("username")`.
fn request_username_parameter(req: &HttpRequest, body: &[u8]) -> Option<String> {
    let mut encoded = req.query_string().to_string();
    let content_type = header_value(req, "Content-Type")
        .unwrap_or("")
        .to_ascii_lowercase();
    let append_body = content_type.starts_with("application/x-www-form-urlencoded")
        || (content_type.is_empty() && !body.is_empty() && body.contains(&b'='));
    if append_body && !body.is_empty() {
        let text = String::from_utf8_lossy(body);
        if !text.trim().is_empty() {
            if !encoded.is_empty() {
                encoded.push('&');
            }
            encoded.push_str(&text);
        }
    }
    let pairs = serde_urlencoded::from_str::<Vec<(String, String)>>(&encoded).ok()?;
    pairs
        .into_iter()
        .find(|(key, value)| key == "username" && !is_blank(value))
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;
    use batata_common::IdentityContext;

    #[test]
    fn xff_first_segment_wins_over_x_real_ip() {
        let req = TestRequest::default()
            .insert_header(("X-Forwarded-For", "198.51.100.7, 10.0.0.1"))
            .insert_header(("X-Real-IP", "203.0.113.9"))
            .to_http_request();
        assert_eq!(request_src_ip(&req), "198.51.100.7");
    }

    #[test]
    fn x_real_ip_used_when_xff_absent() {
        let req = TestRequest::default()
            .insert_header(("X-Real-IP", "203.0.113.9"))
            .to_http_request();
        assert_eq!(request_src_ip(&req), "203.0.113.9");
    }

    #[test]
    fn blank_xff_falls_back_to_x_real_ip() {
        let req = TestRequest::default()
            .insert_header(("X-Forwarded-For", " , "))
            .insert_header(("X-Real-IP", "203.0.113.9"))
            .to_http_request();
        assert_eq!(request_src_ip(&req), "203.0.113.9");
    }

    #[test]
    fn peer_address_used_when_no_headers() {
        let req = TestRequest::default()
            .peer_addr("127.0.0.1:12345".parse().unwrap())
            .to_http_request();
        assert_eq!(request_src_ip(&req), "127.0.0.1");
    }

    #[test]
    fn identity_overrides_username_parameter() {
        let req = TestRequest::default()
            .uri("/nacos/v3/admin/cs/config?username=form-user")
            .insert_header(("Content-Type", "application/x-www-form-urlencoded"))
            .to_http_request();
        req.extensions_mut().insert(IdentityContext {
            username: "alice".to_string(),
            ..IdentityContext::default()
        });
        let body = b"username=body-user";
        assert_eq!(request_src_user(&req, body), "alice");
        assert_eq!(resolve_src_user(&req, body, Some("explicit")), "explicit");
    }

    #[test]
    fn username_form_parameter_used_when_identity_blank() {
        let req = TestRequest::default()
            .uri("/nacos/v3/admin/cs/config")
            .insert_header(("Content-Type", "application/x-www-form-urlencoded"))
            .to_http_request();
        let body = b"dataId=a&username=sdkdiff-state-probe";
        assert_eq!(request_src_user(&req, body), "sdkdiff-state-probe");
        assert_eq!(
            resolve_src_user(&req, body, Some("   ")),
            "sdkdiff-state-probe"
        );
    }

    #[test]
    fn username_query_parameter_used_for_empty_body() {
        let req = TestRequest::default()
            .uri("/nacos/v3/admin/cs/config?username=query-user")
            .to_http_request();
        assert_eq!(request_src_user(&req, b""), "query-user");
    }
}
