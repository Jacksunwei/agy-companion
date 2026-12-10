//! Schema-guided repair of tool-call arguments returned by OpenCode Go models.
//!
//! Many open-weight models serialize a nested object parameter as a JSON *string*
//! (`{"Arguments": "{\"id\":1}"}`) even when the declared schema leaves the field untyped
//! or asks for an object. GPT and Gemini models emit a real object there. Antigravity's
//! generic MCP tool declares `Arguments` as raw JSON, so a stringified value reaches the
//! MCP server as a string and the call fails. This module repairs such values using the
//! tool schemas the request declared, and never touches fields declared as strings.

use std::collections::HashMap;

use serde_json::Value;

/// Bounds recursion into hostile or pathological schemas and argument values.
const MAX_REPAIR_DEPTH: usize = 32;

/// Declared `parameters` schemas keyed by tool name, taken from the upstream request.
#[derive(Debug, Clone, Default)]
pub struct ToolSchemas {
    by_name: HashMap<String, Value>,
}

impl ToolSchemas {
    /// Reads `tools` from a translated chat-completions (`tools[].function`) or Responses
    /// (`tools[]`) request body.
    pub fn from_upstream_request(body: &Value) -> Self {
        let mut by_name = HashMap::new();
        for tool in body
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let decl = tool.get("function").unwrap_or(tool);
            if let (Some(name), Some(params)) = (
                decl.get("name").and_then(Value::as_str),
                decl.get("parameters"),
            ) {
                by_name.insert(name.to_string(), params.clone());
            }
        }
        Self { by_name }
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// Returns `args` (a JSON object, or a string holding one) with stringified JSON
    /// unwrapped wherever the tool's schema expects an object or array, or leaves the
    /// field untyped. Unknown tools and unparsable arguments are returned unchanged.
    pub fn repair(&self, tool_name: &str, args: Value) -> Value {
        let Some(schema) = self.by_name.get(tool_name) else {
            return args;
        };
        let mut value = match args {
            Value::String(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(parsed @ Value::Object(_)) => parsed,
                _ => return Value::String(raw),
            },
            other => other,
        };
        repair_value(&mut value, schema, 0);
        value
    }

    /// Repairs every `candidates[].content.parts[].functionCall.args` in a Gemini response.
    pub fn repair_gemini_function_calls(&self, response: &mut Value) {
        if self.is_empty() {
            return;
        }
        let Some(candidates) = response.get_mut("candidates").and_then(Value::as_array_mut) else {
            return;
        };
        for candidate in candidates {
            let Some(parts) = candidate
                .pointer_mut("/content/parts")
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for part in parts {
                let Some(call) = part.get_mut("functionCall").and_then(Value::as_object_mut) else {
                    continue;
                };
                let Some(name) = call.get("name").and_then(Value::as_str).map(str::to_string)
                else {
                    continue;
                };
                if let Some(args) = call.get_mut("args") {
                    *args = self.repair(&name, args.take());
                }
            }
        }
    }
}

/// Which JSON container kinds a schema accepts for a stringified value.
#[derive(Clone, Copy)]
struct Accepts {
    object: bool,
    array: bool,
}

fn accepts_json_container(schema: &Value) -> Option<Accepts> {
    let obj = match schema {
        Value::Bool(true) => {
            return Some(Accepts {
                object: true,
                array: true,
            });
        }
        Value::Object(obj) => obj,
        _ => return None,
    };
    match obj.get("type") {
        // Untyped (raw JSON) field: only when nothing else pins it to a string value.
        None => {
            if [
                "$ref",
                "enum",
                "const",
                "anyOf",
                "oneOf",
                "allOf",
                "not",
                "if",
                "then",
                "else",
                "pattern",
                "format",
                "minLength",
                "maxLength",
                "contentMediaType",
                "contentEncoding",
            ]
            .iter()
            .any(|k| obj.contains_key(*k))
            {
                return None;
            }
            Some(Accepts {
                object: true,
                array: true,
            })
        }
        Some(Value::String(t)) => match t.as_str() {
            "object" => Some(Accepts {
                object: true,
                array: false,
            }),
            "array" => Some(Accepts {
                object: false,
                array: true,
            }),
            _ => None,
        },
        Some(Value::Array(types)) => {
            let has = |name: &str| types.iter().any(|t| t.as_str() == Some(name));
            if has("string") {
                return None;
            }
            let accepts = Accepts {
                object: has("object"),
                array: has("array"),
            };
            (accepts.object || accepts.array).then_some(accepts)
        }
        _ => None,
    }
}

fn unwrap_stringified(value: &mut Value, schema: &Value) {
    let Value::String(raw) = value else {
        return;
    };
    let Some(accepts) = accepts_json_container(schema) else {
        return;
    };
    let trimmed = raw.trim_start();
    let looks_like =
        (accepts.object && trimmed.starts_with('{')) || (accepts.array && trimmed.starts_with('['));
    if !looks_like {
        return;
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(parsed @ Value::Object(_)) if accepts.object => *value = parsed,
        Ok(parsed @ Value::Array(_)) if accepts.array => *value = parsed,
        _ => {}
    }
}

fn repair_value(value: &mut Value, schema: &Value, depth: usize) {
    if depth >= MAX_REPAIR_DEPTH {
        return;
    }
    unwrap_stringified(value, schema);
    match value {
        Value::Object(fields) => {
            let Some(props) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            for (key, field) in fields.iter_mut() {
                if let Some(field_schema) = props.get(key) {
                    repair_value(field, field_schema, depth + 1);
                }
            }
        }
        Value::Array(items) => {
            let Some(item_schema) = schema.get("items") else {
                return;
            };
            for item in items {
                repair_value(item, item_schema, depth + 1);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mcp_schemas() -> ToolSchemas {
        // Shape of Antigravity's lazy-loaded MCP tool: `Arguments` is untyped raw JSON.
        ToolSchemas::from_upstream_request(&json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "call_mcp_tool",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "ServerName": { "type": "string" },
                            "ToolName": { "type": "string" },
                            "Arguments": { "description": "Arguments to pass to the tool." }
                        },
                        "required": ["ServerName", "ToolName", "Arguments"]
                    }
                }
            }, {
                "type": "function",
                "function": {
                    "name": "write_file",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "content": { "type": "string" },
                            "options": {
                                "type": "object",
                                "properties": { "tags": { "type": "array", "items": { "type": "string" } } }
                            },
                            "edits": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": { "meta": { "type": ["object", "null"] } }
                                }
                            }
                        }
                    }
                }
            }]
        }))
    }

    #[test]
    fn stringified_untyped_mcp_arguments_become_an_object() {
        let repaired = mcp_schemas().repair(
            "call_mcp_tool",
            json!("{\"ServerName\":\"example-server\",\"ToolName\":\"get_item\",\"Arguments\":\"{\\\"user\\\":1}\"}"),
        );
        assert_eq!(
            repaired,
            json!({ "ServerName": "example-server", "ToolName": "get_item", "Arguments": { "user": 1 } })
        );
    }

    #[test]
    fn responses_api_tool_shape_is_recognized() {
        let schemas = ToolSchemas::from_upstream_request(&json!({
            "tools": [{
                "type": "function",
                "name": "call_mcp_tool",
                "parameters": { "type": "object", "properties": { "Arguments": {} } }
            }]
        }));
        assert_eq!(
            schemas.repair("call_mcp_tool", json!({ "Arguments": "{}" })),
            json!({ "Arguments": {} })
        );
    }

    #[test]
    fn string_typed_fields_keep_json_looking_text() {
        let args = json!({ "content": "{\"not\":\"parsed\"}" });
        assert_eq!(mcp_schemas().repair("write_file", args.clone()), args);
    }

    #[test]
    fn ref_and_string_constraint_schemas_keep_json_looking_text() {
        let schemas = ToolSchemas::from_upstream_request(&json!({
            "tools": [{
                "type": "function",
                "name": "doc_tool",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ref_field": { "$ref": "#/$defs/JsonText" },
                        "min_len_field": { "minLength": 1 }
                    }
                }
            }]
        }));
        let args = json!({ "ref_field": "{\"a\":1}", "min_len_field": "[1,2]" });
        assert_eq!(schemas.repair("doc_tool", args.clone()), args);
    }

    #[test]
    fn typed_object_and_nested_array_fields_are_unwrapped() {
        let repaired = mcp_schemas().repair(
            "write_file",
            json!({
                "options": "{\"tags\":\"[\\\"a\\\"]\"}",
                "edits": "[{\"meta\":\"{\\\"k\\\":true}\"}]"
            }),
        );
        assert_eq!(
            repaired,
            json!({
                "options": { "tags": ["a"] },
                "edits": [{ "meta": { "k": true } }]
            })
        );
    }

    #[test]
    fn invalid_or_mismatched_json_strings_are_left_alone() {
        let schemas = mcp_schemas();
        // Not JSON at all.
        let plain = json!({ "Arguments": "hello" });
        assert_eq!(schemas.repair("call_mcp_tool", plain.clone()), plain);
        // A JSON array where an object is required.
        let mismatched = json!({ "options": "[1,2]" });
        assert_eq!(schemas.repair("write_file", mismatched.clone()), mismatched);
        // Scalars that happen to parse as JSON stay strings.
        let scalar = json!({ "Arguments": "42" });
        assert_eq!(schemas.repair("call_mcp_tool", scalar.clone()), scalar);
    }

    #[test]
    fn unknown_tools_and_unparsable_arguments_pass_through() {
        let schemas = mcp_schemas();
        assert_eq!(
            schemas.repair("other", json!({ "x": "{\"a\":1}" })),
            json!({ "x": "{\"a\":1}" })
        );
        // Broken top-level JSON is preserved so the downstream translator reports it.
        assert_eq!(
            schemas.repair("call_mcp_tool", json!("{oops")),
            json!("{oops")
        );
    }

    #[test]
    fn union_with_string_and_any_of_or_one_of_are_not_unwrapped() {
        let schemas = ToolSchemas::from_upstream_request(&json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "poly_tool",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "str_or_obj": { "type": ["string", "object"] },
                            "any_field": { "anyOf": [{ "type": "string" }, { "type": "object" }] },
                            "one_field": { "oneOf": [{ "type": "string" }, { "type": "object" }] }
                        }
                    }
                }
            }]
        }));
        let args = json!({
            "str_or_obj": "{\"a\":1}",
            "any_field": "{\"b\":2}",
            "one_field": "[1,2,3]"
        });
        assert_eq!(schemas.repair("poly_tool", args.clone()), args);
    }

    #[test]
    fn repair_stops_at_max_repair_depth() {
        // Build a nested schema of depth MAX_REPAIR_DEPTH + 2 where each level has property `n`.
        let depth = MAX_REPAIR_DEPTH + 2;
        let mut schema = json!({ "type": "object" });
        for _ in 0..depth {
            schema = json!({
                "type": "object",
                "properties": { "n": schema }
            });
        }
        let schemas = ToolSchemas::from_upstream_request(&json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "deep_tool",
                    "parameters": schema
                }
            }]
        }));

        // Place a stringified object at depth MAX_REPAIR_DEPTH (beyond the recursion cap)
        // and another at depth MAX_REPAIR_DEPTH - 1 (inside the cap).
        let mut deep_val = json!("{\"leaf\":true}");
        for _ in 0..MAX_REPAIR_DEPTH {
            deep_val = json!({ "n": deep_val });
        }
        let repaired_deep = schemas.repair("deep_tool", deep_val);
        let mut cursor = &repaired_deep;
        for _ in 0..MAX_REPAIR_DEPTH {
            cursor = &cursor["n"];
        }
        assert_eq!(
            cursor,
            &json!("{\"leaf\":true}"),
            "value at MAX_REPAIR_DEPTH must not be unwrapped"
        );

        let mut shallow_val = json!("{\"leaf\":true}");
        for _ in 0..(MAX_REPAIR_DEPTH - 1) {
            shallow_val = json!({ "n": shallow_val });
        }
        let repaired_shallow = schemas.repair("deep_tool", shallow_val);
        let mut cursor = &repaired_shallow;
        for _ in 0..(MAX_REPAIR_DEPTH - 1) {
            cursor = &cursor["n"];
        }
        assert_eq!(
            cursor,
            &json!({ "leaf": true }),
            "value at MAX_REPAIR_DEPTH - 1 should still be unwrapped"
        );
    }
}
