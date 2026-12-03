use super::{operations, Endpoint, NativePackage};
use serde_json::{json, Value};

pub(super) enum ToolReply {
    Denied(Value),
    Owner(Value),
}

pub(super) fn receive(
    endpoint: &mut Endpoint,
    request: Value,
    native: &mut impl NativePackage,
) -> Option<Value> {
    let method = request.get("method")?.as_str()?;
    if method == "notifications/initialized" {
        endpoint.initialized = true;
        return None;
    }
    let id = request.get("id")?.clone();
    let result = match method {
        "initialize" => {
            let capabilities = if endpoint.tools_only {
                json!({"tools": {}})
            } else {
                json!({"tools": {}, "experimental": {"claude/channel": {}}})
            };
            json!({"protocolVersion": "2024-11-05", "capabilities": capabilities, "serverInfo": {"name": "zodchi-flow", "version": env!("CARGO_PKG_VERSION")}})
        }
        "tools/list" if endpoint.initialized => json!({"tools": [
            {"name":"start_code_package", "description":"Start a code package in this conversation.", "inputSchema":{"type":"object", "properties":{"operationId":{"type":"string"}, "args":{"type":"object"}}, "required":["operationId", "args"], "additionalProperties":false}},
            {"name":"resume_code_package", "description":"Resume a package owned by this conversation.", "inputSchema":{"type":"object", "properties":{"operationId":{"type":"string"}, "runId":{"type":"string"}}, "required":["operationId", "runId"], "additionalProperties":false}}
        ]}),
        "tools/call" if endpoint.initialized => {
            return Some(match tool_call(&endpoint.binding, &request, native) {
                ToolReply::Denied(frame) | ToolReply::Owner(frame) => frame,
            });
        }
        "ping" => json!({}),
        _ => {
            return Some(
                json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method unavailable"}}),
            )
        }
    };
    Some(json!({"jsonrpc":"2.0", "id":id, "result":result}))
}

pub(super) fn tool_call(
    binding: &super::LiveBinding,
    request: &Value,
    native: &mut impl NativePackage,
) -> ToolReply {
    if binding.validate().is_err() {
        return ToolReply::Denied(json!({"jsonrpc":"2.0", "id":request["id"], "result":{
            "isError":true, "content":[{"type":"text", "text":"Conversation unavailable. This tool call was denied before execution."}]
        }}));
    }
    let params = &request["params"];
    let name = params["name"].as_str().unwrap_or("");
    let result = match operations::call(binding, name, &params["arguments"], native) {
        Ok(value) => json!({"content":[{"type":"text", "text":value.to_string()}]}),
        Err(error) => json!({"isError":true, "content":[{"type":"text", "text":error.0}]}),
    };
    ToolReply::Owner(json!({"jsonrpc":"2.0", "id":request["id"], "result":result}))
}
