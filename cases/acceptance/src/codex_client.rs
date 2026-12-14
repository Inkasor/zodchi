//! A local stdio peer for the real gateway process. Its script and log live
//! next to the test job. It never opens a user account.
use super::*;
use serde_json::json;
use std::io::{self, BufRead};

pub fn request() -> Value {
    json!({"role":{"kind":"text","model":"m1","effort":"high","timeoutMin":0.5},"prompt":"question","images":[]})
}
impl Lab {
    pub fn codex(&self, key: &str, req: &Value, dialogue: Value) -> Value {
        put(self.job(key).join("dialogue.json"), dialogue.to_string());
        self.perform(key, req)
    }
    pub fn capture(&self, key: &str, file: &str) -> Value {
        json_file(self.job(key).join(file))
    }
}
fn send(message: Value) {
    println!("{message}");
    io::stdout().flush().unwrap();
}
pub fn run(args: &[String]) -> ! {
    let dir = Path::new("..");
    let dialogue = if dir.join("dialogue.json").is_file() {
        json_file(dir.join("dialogue.json"))
    } else {
        json!({})
    };
    put(dir.join("client.json"), json!(args).to_string());
    let mut lines = io::stdin().lock().lines();
    while let Some(line) = lines.next() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = &msg["id"];
        let answer = match msg["method"].as_str().unwrap() {
            "initialize" => {
                if let Some(raw) = dialogue["raw"].as_str() {
                    print!("{raw}");
                    io::stdout().flush().unwrap();
                    std::process::exit(0);
                }
                json!({})
            }
            "initialized" => continue,
            "config/read" => json!({"config":{}}),
            "model/list" => {
                put(dir.join("listed.json"), msg["params"].to_string());
                if dialogue["noPersistent"] == true {
                    json!({"data":[{"model":"gpt-6.3-astra","supportedReasoningEfforts":[{"reasoningEffort":"max"}]},
                          {"model":"different","supportedReasoningEfforts":[{"reasoningEffort":"persistent"}]}]})
                } else if dialogue["paged"] == true && msg["params"]["cursor"].is_null() {
                    json!({"data":[],"nextCursor":"next"})
                } else {
                    json!({"data":[{"model":"gpt-6.3-astra","supportedReasoningEfforts":[{"reasoningEffort":"persistent"}]}]})
                }
            }
            "thread/start" => {
                put(dir.join("opened.json"), msg["params"].to_string());
                json!({"thread":{"id":"th"},"model":dialogue["reroute"].as_str().unwrap_or(msg["params"]["model"].as_str().unwrap_or("m1"))})
            }
            "turn/start" => {
                put(dir.join("turn.json"), msg["params"].to_string());
                if let Some(requests) = dialogue["requests"].as_array() {
                    let mut replies = Vec::<Value>::new();
                    for request in requests {
                        send(request.clone());
                        replies
                            .push(serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap());
                    }
                    put(dir.join("replies.json"), json!(replies).to_string());
                }
                if !dialogue["reject"].is_null() {
                    send(json!({"id":id,"error":dialogue["reject"]}));
                    std::process::exit(0);
                }
                send(json!({"id":id,"result":{"turn":{"id":"tu"}}}));
                if let Some(notes) = dialogue["notes"].as_array() {
                    for msg in notes {
                        send(msg.clone());
                    }
                } else {
                    send(
                        json!({"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"OK"}}}),
                    );
                }
                let err = &dialogue["error"];
                let status = if err.is_null() { "completed" } else { "failed" };
                send(
                    json!({"method":"turn/completed","params":{"threadId":"th","turnId":"tu","turn":{"id":"tu","status":status,"error":err}}}),
                );
                std::process::exit(0);
            }
            _ => std::process::exit(2),
        };
        send(json!({"id":id,"result":answer}));
    }
    std::process::exit(0)
}
