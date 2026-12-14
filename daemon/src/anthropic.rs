//! O formato Messages da Anthropic (o que o Claude Code fala) de e para o formato interno do servidor (o da OpenAI, que
//! `api::flatten` e `api::parse_tools` já entendem).

use serde_json::{json, Value};

use crate::api::Call;
use crate::tools;

/// O modelo "pequeno" do Claude Code (títulos, classificações): respondido localmente, sem gastar o Gemini.
pub const LOCAL_MODEL_ID: &str = "gemfix-local";
/// O prompt de sistema do Claude Code é enorme; o que passa disto é cortado.
pub const MAX_SYSTEM_CHARS: usize = 4_000;

/// Um pedido `/v1/messages` como um corpo no formato `chat/completions` (`messages`, `tools`, `stream`, `model`).
pub fn to_openai(body: &Value) -> Result<Value, String> {
    let list = body.get("messages").and_then(Value::as_array).ok_or("`messages` ausente ou inválido")?;
    let mut out: Vec<Value> = Vec::new();
    let system = blocks_text(body.get("system").unwrap_or(&Value::Null));
    if !system.trim().is_empty() {
        out.push(json!({ "role": "system", "content": tools::cut(&system, MAX_SYSTEM_CHARS) }));
    }
    for m in list {
        let role = m.get("role").and_then(Value::as_str).ok_or("mensagem sem `role`")?;
        let content = m.get("content").unwrap_or(&Value::Null);
        let Some(blocks) = content.as_array() else {
            out.push(json!({ "role": role, "content": content.as_str().unwrap_or("") }));
            continue;
        };
        let mut text: Vec<String> = Vec::new();
        let mut calls: Vec<Value> = Vec::new();
        let mut results: Vec<Value> = Vec::new();
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => text.push(b.get("text").and_then(Value::as_str).unwrap_or("").to_string()),
                Some("tool_use") => calls.push(json!({
                    "id": b.get("id").and_then(Value::as_str).unwrap_or(""),
                    "type": "function",
                    "function": { "name": b.get("name").and_then(Value::as_str).unwrap_or("?"), "arguments": b.get("input").cloned().unwrap_or_else(|| json!({})).to_string() }
                })),
                Some("tool_result") => {
                    let body = blocks_text(b.get("content").unwrap_or(&Value::Null));
                    let body = if b.get("is_error").and_then(Value::as_bool).unwrap_or(false) { format!("[erro] {body}") } else { body };
                    results.push(json!({ "role": "tool", "tool_call_id": b.get("tool_use_id").and_then(Value::as_str).unwrap_or(""), "content": body }));
                }
                Some("image") => text.push("[imagem omitida]".into()),
                _ => {}
            }
        }
        out.extend(results);
        let text = text.join("\n");
        if role == "assistant" {
            let mut msg = json!({ "role": "assistant", "content": text });
            if !calls.is_empty() {
                msg["tool_calls"] = json!(calls);
            }
            out.push(msg);
        } else if !text.is_empty() {
            out.push(json!({ "role": role, "content": text }));
        }
    }
    let tools: Vec<Value> = body
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let name = t.get("name")?.as_str()?;
            Some(json!({ "type": "function", "function": { "name": name, "description": t.get("description").and_then(Value::as_str).unwrap_or(""), "parameters": t.get("input_schema").cloned().unwrap_or(Value::Null) } }))
        })
        .collect();
    let mut result = json!({ "messages": out, "stream": body.get("stream").and_then(Value::as_bool).unwrap_or(false) });
    if !tools.is_empty() {
        result["tools"] = json!(tools);
    }
    if let Some(model) = body.get("model") {
        result["model"] = model.clone();
    }
    Ok(result)
}

/// Texto de um conteúdo que pode ser string ou lista de blocos `{type: "text", text}`.
fn blocks_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn tool_id(id: &str, index: usize) -> String {
    format!("toolu_{}{index}", id.trim_start_matches("msg_"))
}

pub fn message_json(id: &str, model: &str, visible: &str, calls: &[Call], input_tokens: usize, output_tokens: usize) -> Value {
    let mut content: Vec<Value> = Vec::new();
    if !visible.is_empty() || calls.is_empty() {
        content.push(json!({ "type": "text", "text": visible }));
    }
    for (i, c) in calls.iter().enumerate() {
        content.push(json!({ "type": "tool_use", "id": tool_id(id, i), "name": c.name, "input": c.arguments }));
    }
    json!({
        "id": id, "type": "message", "role": "assistant", "model": model, "content": content,
        "stop_reason": if calls.is_empty() { "end_turn" } else { "tool_use" }, "stop_sequence": null,
        "usage": { "input_tokens": input_tokens, "output_tokens": output_tokens }
    })
}

fn event(kind: &str, data: Value) -> String {
    format!("event: {kind}\ndata: {data}\n\n")
}

/// O início de um stream (`message_start`): vai antes de esperar o Gemini, junto do cabeçalho HTTP.
pub fn sse_start(id: &str, model: &str, input_tokens: usize) -> String {
    event(
        "message_start",
        json!({ "type": "message_start", "message": { "id": id, "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": null, "stop_sequence": null, "usage": { "input_tokens": input_tokens, "output_tokens": 0 } } }),
    )
}

/// Os eventos de uma resposta completa (já pronta), na ordem do protocolo, começando por `message_start`.
pub fn sse_events(id: &str, model: &str, visible: &str, calls: &[Call], input_tokens: usize, output_tokens: usize) -> Vec<String> {
    let mut events = vec![sse_start(id, model, input_tokens)];
    events.extend(sse_body(id, visible, calls, output_tokens));
    events
}

/// Tudo depois do `message_start`.
pub fn sse_body(id: &str, visible: &str, calls: &[Call], output_tokens: usize) -> Vec<String> {
    let mut events = Vec::new();
    let mut index = 0;
    if !visible.is_empty() || calls.is_empty() {
        events.push(event("content_block_start", json!({ "type": "content_block_start", "index": index, "content_block": { "type": "text", "text": "" } })));
        events.push(event("content_block_delta", json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": visible } })));
        events.push(event("content_block_stop", json!({ "type": "content_block_stop", "index": index })));
        index += 1;
    }
    for (i, c) in calls.iter().enumerate() {
        events.push(event("content_block_start", json!({ "type": "content_block_start", "index": index, "content_block": { "type": "tool_use", "id": tool_id(id, i), "name": c.name, "input": {} } })));
        events.push(event("content_block_delta", json!({ "type": "content_block_delta", "index": index, "delta": { "type": "input_json_delta", "partial_json": c.arguments.to_string() } })));
        events.push(event("content_block_stop", json!({ "type": "content_block_stop", "index": index })));
        index += 1;
    }
    let stop = if calls.is_empty() { "end_turn" } else { "tool_use" };
    events.push(event("message_delta", json!({ "type": "message_delta", "delta": { "stop_reason": stop, "stop_sequence": null }, "usage": { "output_tokens": output_tokens } })));
    events.push(event("message_stop", json!({ "type": "message_stop" })));
    events
}

/// O evento de keepalive do protocolo.
pub const SSE_PING: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";

pub fn error_json(kind: &str, message: &str) -> Value {
    json!({ "type": "error", "error": { "type": kind, "message": message } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_em_texto_ou_blocos_e_cortado() {
        let a = to_openai(&json!({ "system": "regras", "messages": [{ "role": "user", "content": "oi" }] })).unwrap();
        assert_eq!(a["messages"][0], json!({ "role": "system", "content": "regras" }));
        assert_eq!(a["messages"][1], json!({ "role": "user", "content": "oi" }));
        let b = to_openai(&json!({ "system": [{ "type": "text", "text": "um" }, { "type": "text", "text": "dois" }], "messages": [{ "role": "user", "content": "x" }] })).unwrap();
        assert_eq!(b["messages"][0]["content"], "um\ndois");
        let grande = "a".repeat(MAX_SYSTEM_CHARS * 2);
        let c = to_openai(&json!({ "system": grande, "messages": [{ "role": "user", "content": "x" }] })).unwrap();
        let sys = c["messages"][0]["content"].as_str().unwrap();
        assert!(sys.chars().count() < MAX_SYSTEM_CHARS + 200 && sys.contains("[gemfix: cortado"), "{}", sys.len());
        let sem = to_openai(&json!({ "messages": [{ "role": "user", "content": "x" }] })).unwrap();
        assert_eq!(sem["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn tool_use_e_tool_result_viram_o_formato_interno() {
        let body = json!({ "messages": [
            { "role": "user", "content": "leia a.txt" },
            { "role": "assistant", "content": [
                { "type": "text", "text": "Lendo." },
                { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": { "file_path": "a.txt" } }
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_1", "content": [{ "type": "text", "text": "conteudo" }] },
                { "type": "text", "text": "e agora?" }
            ] }
        ] });
        let out = to_openai(&body).unwrap();
        let m = out["messages"].as_array().unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(m[1]["content"], "Lendo.");
        assert_eq!(m[1]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(m[1]["tool_calls"][0]["function"]["name"], "Read");
        assert_eq!(m[1]["tool_calls"][0]["function"]["arguments"], "{\"file_path\":\"a.txt\"}");
        assert_eq!(m[2], json!({ "role": "tool", "tool_call_id": "toolu_1", "content": "conteudo" }));
        assert_eq!(m[3], json!({ "role": "user", "content": "e agora?" }));
    }

    #[test]
    fn tool_result_com_erro_texto_simples_e_varios() {
        let body = json!({ "messages": [{ "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "a", "content": "falhou", "is_error": true },
            { "type": "tool_result", "tool_use_id": "b", "content": "ok" },
            { "type": "image", "source": {} }
        ] }] });
        let m = to_openai(&body).unwrap()["messages"].as_array().unwrap().clone();
        assert_eq!(m[0]["content"], "[erro] falhou");
        assert_eq!(m[1]["content"], "ok");
        assert_eq!(m[2], json!({ "role": "user", "content": "[imagem omitida]" }));
    }

    #[test]
    fn tools_input_schema_vira_function_parameters() {
        let body = json!({ "model": "gemini-web", "stream": true, "messages": [{ "role": "user", "content": "x" }],
            "tools": [{ "name": "Read", "description": "Lê.", "input_schema": { "type": "object", "properties": { "file_path": { "type": "string" } }, "required": ["file_path"] } }] });
        let out = to_openai(&body).unwrap();
        assert_eq!(out["stream"], true);
        assert_eq!(out["model"], "gemini-web");
        assert_eq!(out["tools"][0]["function"]["name"], "Read");
        assert_eq!(out["tools"][0]["function"]["parameters"]["required"][0], "file_path");
    }

    #[test]
    fn sem_messages_e_erro() {
        assert!(to_openai(&json!({})).is_err());
        assert!(to_openai(&json!({ "messages": "x" })).is_err());
    }

    fn call(name: &str, args: Value) -> Call {
        Call { name: name.into(), arguments: args }
    }

    #[test]
    fn mensagem_com_texto_e_tool_use() {
        let m = message_json("msg_1", "gemini-web", "Lendo.", &[call("Read", json!({ "file_path": "a" }))], 10, 5);
        assert_eq!(m["type"], "message");
        assert_eq!(m["role"], "assistant");
        assert_eq!(m["stop_reason"], "tool_use");
        assert_eq!(m["content"][0], json!({ "type": "text", "text": "Lendo." }));
        assert_eq!(m["content"][1]["type"], "tool_use");
        assert_eq!(m["content"][1]["name"], "Read");
        assert_eq!(m["content"][1]["input"], json!({ "file_path": "a" }));
        assert!(m["content"][1]["id"].as_str().unwrap().starts_with("toolu_"));
        assert_eq!(m["usage"], json!({ "input_tokens": 10, "output_tokens": 5 }));
    }

    #[test]
    fn mensagem_so_com_tool_use_e_vazia_e_texto() {
        let only = message_json("m", "x", "", &[call("Bash", json!({ "command": "ls" }))], 1, 1);
        assert_eq!(only["content"].as_array().unwrap().len(), 1);
        assert_eq!(only["content"][0]["type"], "tool_use");
        let text = message_json("m", "x", "oi", &[], 1, 1);
        assert_eq!(text["stop_reason"], "end_turn");
        let empty = message_json("m", "x", "", &[], 1, 1);
        assert_eq!(empty["content"], json!([{ "type": "text", "text": "" }]));
    }

    #[test]
    fn sse_na_ordem_e_json_dos_argumentos_inteiro() {
        let events = sse_events("msg_1", "gemini-web", "Oi", &[call("Read", json!({ "file_path": "a.txt" }))], 3, 4);
        let types: Vec<String> = events
            .iter()
            .map(|e| {
                let data = e.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
                serde_json::from_str::<Value>(data).unwrap()["type"].as_str().unwrap().to_string()
            })
            .collect();
        assert_eq!(
            types,
            ["message_start", "content_block_start", "content_block_delta", "content_block_stop", "content_block_start", "content_block_delta", "content_block_stop", "message_delta", "message_stop"]
        );
        assert!(events[0].starts_with("event: message_start\n"));
        let partial: String = events
            .iter()
            .filter_map(|e| serde_json::from_str::<Value>(e.lines().find_map(|l| l.strip_prefix("data: "))?).ok())
            .filter(|v| v["delta"]["type"] == "input_json_delta")
            .map(|v| v["delta"]["partial_json"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(serde_json::from_str::<Value>(&partial).unwrap(), json!({ "file_path": "a.txt" }));
        let last_delta = serde_json::from_str::<Value>(events[7].lines().find_map(|l| l.strip_prefix("data: ")).unwrap()).unwrap();
        assert_eq!(last_delta["delta"]["stop_reason"], "tool_use");
        assert_eq!(last_delta["usage"]["output_tokens"], 4);
    }

    #[test]
    fn erro_no_formato_da_anthropic() {
        assert_eq!(error_json("api_error", "caiu"), json!({ "type": "error", "error": { "type": "api_error", "message": "caiu" } }));
    }
}
