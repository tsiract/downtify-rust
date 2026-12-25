//! The Subsonic wire format: the response envelope, errors, and XML, JSON
//! and JSONP output.
//!
//! Answers are built as `serde_json` values the way the JSON format has them
//! (`{"album": [{...}, ...]}`) and turned into XML by one rule: a scalar is an
//! attribute, an object is a child element, an array is that element repeated,
//! and a `value` key is the element's text (`<lyrics>`).
//!
//! This reproduces `downtify/subsonic/protocol.py`.

use serde_json::{Map, Value};

/// The Subsonic API version answered.
pub const API_VERSION: &str = "1.16.1";
/// The server type reported in the envelope.
pub const SERVER_TYPE: &str = "downtify";
/// The XML namespace of the `subsonic-response` element.
pub const XML_NAMESPACE: &str = "http://subsonic.org/restapi";

// Error codes (subsonic.org/pages/api.jsp, opensubsonic.github.io).
/// A generic error.
pub const GENERIC: i64 = 0;
/// A required parameter is missing.
pub const MISSING_PARAMETER: i64 = 10;
/// The client asks for an API version this server does not answer.
pub const CLIENT_TOO_OLD: i64 = 20;
/// The username or password is wrong.
pub const WRONG_CREDENTIALS: i64 = 40;
/// Token authentication is not supported.
pub const TOKEN_NOT_SUPPORTED: i64 = 41;
/// Authentication is not supported.
pub const AUTH_NOT_SUPPORTED: i64 = 42;
/// More than one authentication mode was sent at once.
pub const CONFLICTING_AUTH: i64 = 43;
/// The OpenSubsonic `apiKey` is invalid.
pub const INVALID_API_KEY: i64 = 44;
/// The signed-in account is not allowed to do this.
pub const NOT_AUTHORIZED: i64 = 50;
/// The item asked for does not exist.
pub const NOT_FOUND: i64 = 70;

/// An error answered as `status="failed"` with its code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsonicError {
    /// The Subsonic error code.
    pub code: i64,
    /// The message shown to the app.
    pub message: String,
}

impl SubsonicError {
    /// An error with the given code and message.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        SubsonicError {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SubsonicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SubsonicError {}

/// The `MISSING_PARAMETER` error for a required parameter.
pub fn missing(name: &str) -> SubsonicError {
    SubsonicError::new(
        MISSING_PARAMETER,
        format!("Required parameter is missing: {name}"),
    )
}

/// The `NOT_FOUND` error for an item.
pub fn not_found(what: &str) -> SubsonicError {
    SubsonicError::new(NOT_FOUND, format!("{what} not found"))
}

/// The `subsonic-response` object of an answer.
///
/// `payload` is merged into the body on success, `error` renders the failure
/// form instead; exactly one of them is used.
pub fn envelope(payload: Option<Map<String, Value>>, error: Option<&SubsonicError>) -> Value {
    let mut body = Map::new();
    body.insert(
        "status".into(),
        Value::String(if error.is_some() { "failed" } else { "ok" }.into()),
    );
    body.insert("version".into(), Value::String(API_VERSION.into()));
    body.insert("type".into(), Value::String(SERVER_TYPE.into()));
    body.insert(
        "serverVersion".into(),
        Value::String(downtify_core::config::app::VERSION.into()),
    );
    body.insert("openSubsonic".into(), Value::Bool(true));
    if let Some(err) = error {
        let mut error_body = Map::new();
        error_body.insert("code".into(), Value::from(err.code));
        error_body.insert("message".into(), Value::String(err.message.clone()));
        body.insert("error".into(), Value::Object(error_body));
    } else if let Some(payload) = payload {
        for (key, value) in payload {
            body.insert(key, value);
        }
    }
    let mut root = Map::new();
    root.insert("subsonic-response".into(), Value::Object(body));
    Value::Object(root)
}

/// A value the way it is written: booleans as `true`/`false`, an integer-valued
/// float without its `.0`, everything else as its own text.
fn scalar(value: &Value) -> String {
    match value {
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(uint) = number.as_u64() {
                uint.to_string()
            } else if let Some(float) = number.as_f64() {
                if float.fract() == 0.0 {
                    (float as i64).to_string()
                } else {
                    float.to_string()
                }
            } else {
                number.to_string()
            }
        }
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The `&`, `<` and `>` of a text node.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// `escape`, plus the whitespace entities `quoteattr` folds in.
fn escape_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            _ => out.push(ch),
        }
    }
    out
}

/// An attribute value, quoted the way `xml.sax.saxutils.quoteattr` does.
fn quoteattr(data: &str) -> String {
    let escaped = escape_entities(data);
    if escaped.contains('"') {
        if escaped.contains('\'') {
            format!("\"{}\"", escaped.replace('"', "&quot;"))
        } else {
            format!("'{escaped}'")
        }
    } else {
        format!("\"{escaped}\"")
    }
}

/// Write one element: an array repeats it, an object splits into attributes and
/// children, a bare scalar becomes its text. `leading` is an attribute written
/// before the object's own (the `xmlns` of the root).
fn element(name: &str, value: &Value, leading: Option<(&str, &str)>, out: &mut String) {
    match value {
        Value::Array(items) => {
            for item in items {
                element(name, item, None, out);
            }
        }
        Value::Object(map) => element_object(name, map, leading, out),
        other => {
            let mut attrs = String::new();
            if let Some((key, text)) = leading {
                attrs.push_str(&format!(" {key}={}", quoteattr(text)));
            }
            out.push_str(&format!(
                "<{name}{attrs}>{}</{name}>",
                escape(&scalar(other))
            ));
        }
    }
}

fn element_object(
    name: &str,
    map: &Map<String, Value>,
    leading: Option<(&str, &str)>,
    out: &mut String,
) {
    let mut attrs = String::new();
    if let Some((key, text)) = leading {
        attrs.push_str(&format!(" {key}={}", quoteattr(text)));
    }
    let mut children: Vec<(&String, &Value)> = Vec::new();
    let mut text: Option<String> = None;
    for (key, item) in map {
        if item.is_null() {
            continue;
        }
        if key == "value" && !item.is_object() && !item.is_array() {
            text = Some(scalar(item));
        } else if item.is_object() || item.is_array() {
            children.push((key, item));
        } else {
            attrs.push_str(&format!(" {key}={}", quoteattr(&scalar(item))));
        }
    }
    if children.is_empty() && text.is_none() {
        out.push_str(&format!("<{name}{attrs}/>"));
        return;
    }
    out.push_str(&format!("<{name}{attrs}>"));
    if let Some(text) = text {
        out.push_str(&escape(&text));
    }
    for (key, item) in children {
        element(key, item, None, out);
    }
    out.push_str(&format!("</{name}>"));
}

/// The document as XML; the namespace goes first, as in Subsonic's own answers.
pub fn to_xml(document: &Value) -> String {
    let empty = Map::new();
    let body = document
        .get("subsonic-response")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    element_object(
        "subsonic-response",
        body,
        Some(("xmlns", XML_NAMESPACE)),
        &mut out,
    );
    out
}

/// Whether a JSONP callback name is safe to write (OpenSubsonic's own rule).
fn valid_callback(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$' || *byte == b'.')
}

/// `(body, media type)` of `document` in format `fmt`: `xml` (the default),
/// `json`, or `jsonp` with `callback`.
pub fn render(document: &Value, fmt: &str, callback: &str) -> (Vec<u8>, &'static str) {
    let fmt = if fmt.is_empty() { "xml" } else { fmt }.to_ascii_lowercase();
    match fmt.as_str() {
        "json" => (
            serde_json::to_vec(document).unwrap_or_default(),
            "application/json",
        ),
        "jsonp" => {
            let name = if valid_callback(callback) {
                callback
            } else {
                ""
            };
            let data = serde_json::to_string(document).unwrap_or_default();
            let body = format!(
                "{}({data});",
                if name.is_empty() { "callback" } else { name }
            );
            (body.into_bytes(), "application/javascript")
        }
        _ => (to_xml(document).into_bytes(), "text/xml; charset=utf-8"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_ok_envelope_carries_the_payload() {
        let mut payload = Map::new();
        payload.insert("license".into(), json!({"valid": true}));
        let document = envelope(Some(payload), None);
        let body = &document["subsonic-response"];
        assert_eq!(body["status"], "ok");
        assert_eq!(body["version"], "1.16.1");
        assert_eq!(body["type"], "downtify");
        assert_eq!(body["openSubsonic"], true);
        assert_eq!(body["license"]["valid"], true);
        assert!(body.get("error").is_none());
    }

    #[test]
    fn a_failed_envelope_carries_the_error() {
        let error = missing("u");
        let document = envelope(None, Some(&error));
        let body = &document["subsonic-response"];
        assert_eq!(body["status"], "failed");
        assert_eq!(body["error"]["code"], 10);
        assert_eq!(body["error"]["message"], "Required parameter is missing: u");
    }

    #[test]
    fn xml_puts_the_namespace_first_and_splits_attributes_and_children() {
        let document = json!({
            "subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "song": [
                    {"id": "t1", "title": "A & B", "artist": "x\"y", "starred": null,
                     "genres": [{"name": "Pop"}], "value": "text"}
                ]
            }
        });
        let xml = to_xml(&document);
        assert!(xml.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><subsonic-response xmlns=\"http://subsonic.org/restapi\""
        ));
        // An entity in an attribute is quoted, a null is skipped, a nested list
        // repeats its element, and `value` becomes the text.
        assert!(xml.contains("title=\"A &amp; B\""));
        assert!(xml.contains("artist='x\"y'"));
        assert!(!xml.contains("starred"));
        assert!(xml.contains("<genres name=\"Pop\"/>"));
        // The element's text (`value`) is written before its child elements.
        assert!(xml.contains(">text<genres name=\"Pop\"/></song>"));
    }

    #[test]
    fn json_and_jsonp_render_the_document() {
        let document = json!({"subsonic-response": {"status": "ok"}});
        let (body, media) = render(&document, "json", "");
        assert_eq!(media, "application/json");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            r#"{"subsonic-response":{"status":"ok"}}"#
        );

        let (body, media) = render(&document, "jsonp", "my.cb");
        assert_eq!(media, "application/javascript");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            r#"my.cb({"subsonic-response":{"status":"ok"}});"#
        );

        // An unsafe callback falls back to the literal `callback`.
        let (body, _) = render(&document, "jsonp", "1 bad");
        assert!(String::from_utf8(body).unwrap().starts_with("callback("));
    }

    #[test]
    fn integer_floats_lose_their_tail() {
        assert_eq!(scalar(&json!(3.0)), "3");
        assert_eq!(scalar(&json!(3.5)), "3.5");
        assert_eq!(scalar(&json!(true)), "true");
    }
}
