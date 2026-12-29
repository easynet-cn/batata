//! Dual-binding extractor for upstream Nacos console write handlers.
//!
//! Upstream Spring controllers bind plain form objects from **either** the URL
//! query string or an `application/x-www-form-urlencoded` body, while batata's
//! console UI sends JSON for a few endpoints. Extracting the body once and
//! merging query/form/JSON lets one handler satisfy both wire contracts.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use actix_web::dev::{Payload, RequestHead};
use actix_web::{FromRequest, HttpRequest, web};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Actix extractor accepting JSON, form-urlencoded, and query parameters.
pub(crate) struct ConsoleFormOrJson<T>(T);

impl<T> ConsoleFormOrJson<T> {
    pub(crate) fn into_inner(self) -> T {
        self.0
    }
}

fn is_json(head: &RequestHead, body: &[u8]) -> bool {
    let content_type = head
        .headers()
        .get(actix_web::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let trimmed = body.trim_ascii();
    content_type.starts_with("application/json")
        || (trimmed.starts_with(b"{")
            && !content_type.starts_with("application/x-www-form-urlencoded"))
}

/// Merge `application/x-www-form-urlencoded` body pairs and query pairs
/// (query string wins on duplicate keys, matching Nacos `AdminParams`).
pub(crate) fn merge_form_and_query(req: &HttpRequest, body: &[u8]) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    let content_type = req
        .headers()
        .get(actix_web::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if (content_type.starts_with("application/x-www-form-urlencoded")
        || (content_type.is_empty() && !body.trim_ascii().is_empty()))
        && let Ok(pairs) = serde_urlencoded::from_bytes::<Vec<(String, String)>>(body)
    {
        for (k, v) in pairs {
            values.insert(k, v);
        }
    }
    if let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(req.query_string()) {
        for (k, v) in pairs {
            values.insert(k, v);
        }
    }
    values
}

impl<T: DeserializeOwned + 'static> FromRequest for ConsoleFormOrJson<T> {
    type Error = actix_web::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self, Self::Error>>>>;

    fn from_request(req: &HttpRequest, payload: &mut Payload) -> Self::Future {
        let req = req.clone();
        let body = web::Bytes::from_request(&req, payload);
        Box::pin(async move {
            let body = body.await?;
            let value = if is_json(req.head(), &body) {
                serde_json::from_slice::<Value>(&body)
            } else {
                let flat = merge_form_and_query(&req, &body);
                serde_json::to_value(flat)
            }
            .map_err(actix_web::error::ErrorBadRequest)?;
            let parsed: T =
                serde_json::from_value(value).map_err(actix_web::error::ErrorBadRequest)?;
            Ok(ConsoleFormOrJson(parsed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SampleForm {
        #[serde(default)]
        namespace_id: String,
        agent_spec_name: Option<String>,
        based_on_version: Option<String>,
        agent_spec_card: Option<String>,
    }

    #[test]
    fn merges_form_body_and_query_with_query_precedence() {
        let req = TestRequest::post()
            .uri("/draft?namespaceId=public")
            .insert_header(("content-type", "application/x-www-form-urlencoded"))
            .to_http_request();
        let body = b"namespaceId=dev&agentSpecName=demo&basedOnVersion=1.0.0";
        let flat = merge_form_and_query(&req, body);
        let form: SampleForm = serde_json::from_value(serde_json::to_value(flat).unwrap()).unwrap();
        assert_eq!(form.namespace_id, "public", "query wins");
        assert_eq!(form.agent_spec_name.as_deref(), Some("demo"));
        assert_eq!(form.based_on_version.as_deref(), Some("1.0.0"));
        assert!(form.agent_spec_card.is_none());
    }
}
