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
fn anthropic_messages_input_schema_shape_is_recognized_and_repaired() {
    let schemas = ToolSchemas::from_upstream_request(&json!({
        "tools": [{
            "name": "call_mcp_tool",
            "description": "Invoke MCP tool",
            "input_schema": {
                "type": "object",
                "properties": {
                    "ServerName": { "type": "string" },
                    "Arguments": { "description": "Raw JSON arguments" },
                    "Items": { "type": "array", "items": { "type": "object" } }
                }
            }
        }]
    }));
    assert!(!schemas.is_empty());
    let mut response = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "toolu_1",
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "srv",
                            "Arguments": "{\"user\":1}",
                            "Items": "[{\"k\":true}]"
                        }
                    }
                }]
            }
        }]
    });
    schemas.repair_gemini_function_calls(&mut response);
    assert_eq!(
        response["candidates"][0]["content"]["parts"][0]["functionCall"]["args"],
        json!({
            "ServerName": "srv",
            "Arguments": { "user": 1 },
            "Items": [{ "k": true }]
        })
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
