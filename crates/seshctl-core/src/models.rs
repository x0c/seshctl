//! Shared public models and prompt-block normalization.
//!
//! Mirrors Python `seshctl.models` without pulling any protocol
//! SDK into core.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::errors::ControlError;

pub const TEXT_BLOCK: &str = "text";
pub const RESOURCE_LINK_BLOCK: &str = "resource_link";
pub const LEGACY_RESOURCE_BLOCK: &str = "resource";

const EMBEDDED_RESOURCE_KEYS: &[&str] = &["data", "content", "bytes", "text"];

fn default_backend() -> String {
    "tmux".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHandle {
    pub id: String,
    pub runtime: String,
    pub cwd: String,
    #[serde(default)]
    pub native_id: Option<String>,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default = "default_backend")]
    pub backend: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlEvent {
    pub seq: i64,
    pub kind: String,
    pub session_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub data: Map<String, Value>,
    #[serde(default = "default_evidence")]
    pub evidence: String,
    #[serde(default)]
    pub generation: String,
}

fn default_evidence() -> String {
    "unknown".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Completed,
    Failed,
    Interrupted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunResult {
    pub run_id: String,
    pub state: RunState,
    #[serde(default)]
    pub final_response: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub error: Option<Map<String, Value>>,
    #[serde(default = "default_evidence")]
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    ResourceLink {
        uri: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

pub fn text_block(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

pub fn resource_link(
    uri: impl Into<String>,
    title: Option<String>,
    name: Option<String>,
    mime_type: Option<String>,
) -> Result<ContentBlock, ControlError> {
    let uri = uri.into();
    if uri.is_empty() {
        return Err(ControlError::usage("A resource link needs a nonempty URI."));
    }
    Ok(ContentBlock::ResourceLink {
        uri,
        title: title.or(name),
        mime_type,
    })
}

fn normalize_link(obj: &Map<String, Value>, legacy: bool) -> Result<ContentBlock, ControlError> {
    let uri = obj
        .get("uri")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::usage("A resource link needs a string 'uri' field."))?;

    let mut embedded: Vec<&str> = EMBEDDED_RESOURCE_KEYS
        .iter()
        .copied()
        .filter(|k| obj.contains_key(*k))
        .collect();
    embedded.sort_unstable();
    if !embedded.is_empty() {
        return Err(ControlError::unsupported(format!(
            "Embedded resource content ({}) is not a link and is never flattened into text.",
            embedded.join(", ")
        ))
        .with_hint("Send a resource_link with a 'uri' instead of inline content."));
    }

    if legacy {
        let allowed = ["type", "uri", "title", "name", "mimeType"];
        if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
            return Err(ControlError::usage(
                "A legacy 'resource' block carries only link fields (uri plus optional title).",
            ));
        }
    }

    let label = obj
        .get("title")
        .or_else(|| obj.get("name"))
        .and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        });
    let mime_type = obj.get("mimeType").and_then(|v| match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    });

    Ok(ContentBlock::ResourceLink {
        uri: uri.to_string(),
        title: label,
        mime_type,
    })
}

/// Validate and normalize ACP-shaped JSON prompt blocks.
pub fn normalize_prompt(prompt: &[Value]) -> Result<Vec<ContentBlock>, ControlError> {
    if prompt.is_empty() {
        return Err(ControlError::usage(
            "A turn needs a nonempty list of content blocks.",
        ));
    }
    let mut normalized = Vec::with_capacity(prompt.len());
    for block in prompt {
        let obj = block
            .as_object()
            .ok_or_else(|| ControlError::usage("Each prompt block must be an object."))?;
        let kind = obj.get("type").and_then(Value::as_str);
        match kind {
            Some(TEXT_BLOCK) => {
                let text = obj.get("text").and_then(Value::as_str).ok_or_else(|| {
                    ControlError::usage("A text block needs a string 'text' field.")
                })?;
                normalized.push(ContentBlock::Text {
                    text: text.to_string(),
                });
            }
            Some(RESOURCE_LINK_BLOCK) => normalized.push(normalize_link(obj, false)?),
            Some(LEGACY_RESOURCE_BLOCK) => normalized.push(normalize_link(obj, true)?),
            other => {
                return Err(ControlError::unsupported(format!(
                    "Unsupported prompt block type: {:?}. Only 'text' and 'resource_link' blocks are accepted.",
                    other
                )));
            }
        }
    }
    Ok(normalized)
}

/// Human-readable projection of normalized prompt blocks.
pub fn prompt_text(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    parts.push(text.clone());
                }
            }
            ContentBlock::ResourceLink { uri, title, .. } => {
                if let Some(title) = title.as_deref().filter(|t| !t.is_empty()) {
                    parts.push(format!("[resource: {title} <{uri}>]"));
                } else {
                    parts.push(format!("[resource: {uri}]"));
                }
            }
        }
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_prompt_accepts_text_and_resource_link_and_legacy_alias() {
        let raw = vec![
            json!({"type": "text", "text": "hello"}),
            json!({"type": "resource_link", "uri": "file:///a.rs", "name": "a.rs"}),
            json!({"type": "resource", "uri": "file:///b.rs", "mimeType": "text/plain"}),
        ];
        let blocks = normalize_prompt(&raw).expect("valid blocks");
        assert_eq!(
            prompt_text(&blocks),
            "hello\n[resource: a.rs <file:///a.rs>]\n[resource: file:///b.rs]"
        );
    }

    #[test]
    fn normalize_prompt_rejects_embedded_resource() {
        let raw = vec![json!({"type": "resource_link", "uri": "file:///a", "text": "secret"})];
        let err = normalize_prompt(&raw).expect_err("must reject embedded resource");
        assert_eq!(err.code, "unsupported");
        assert_eq!(err.cli_exit_code(), 2);
    }
}
