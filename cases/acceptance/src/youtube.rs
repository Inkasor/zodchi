//! Real private-upload CLI and loopback OAuth. The fetch transport has no upstream.
use crate::lab::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CHANNEL: &str = "UC0000000000000000000000";
const BODY: &[u8] = b"fake video bytes";
const SESSION: &str =
    "https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&upload_id=session-1";
const TOKEN: &str = "fixture";
const SCOPES:&str="https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly";

// Transport only. The fixture responses, browser and all expectations live in Rust.
const WIRE: &str = r#"
import {readFileSync,appendFileSync} from 'node:fs';
const replies=JSON.parse(readFileSync("replies"));
const log=console.log;
console.log=(...args)=>{appendFileSync("stdout",args.join(" ")+"\n");log(...args)};
globalThis.fetch=async(url,{method="GET",headers={},body,redirect}={})=>{
  const row={url:String(url),method,headers:Object.fromEntries(new Headers(headers)),body:body?.toString(),redirect};
  appendFileSync("calls",JSON.stringify(row)+"\n");
  const response=replies.shift();
  return new Response(JSON.stringify(response.body),response);
};
"#;

fn param<'a>(url: &'a str, name: &str) -> &'a str {
    url.split_once('?')
        .unwrap()
        .1
        .split('&')
        .find_map(|p| {
            p.split_once('=')
                .filter(|(k, _)| *k == name)
                .map(|(_, v)| v)
        })
        .expect("missing parameter")
}
fn browser(dir: &Path, done: &AtomicBool) -> bool {
    let start = Instant::now();
    while !done.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(45) {
        if let Ok(out) = std::fs::read_to_string(dir.join("stdout")) {
            if let Some(url) = out
                .lines()
                .find(|s| s.starts_with("https://accounts.google.com/"))
            {
                let port: u16 = param(url, "redirect_uri")
                    .strip_prefix("http%3A%2F%2F127.0.0.1%3A")
                    .unwrap()
                    .parse()
                    .unwrap();
                let state = param(url, "state");
                assert!(!state.is_empty());
                assert_eq!(param(url, "code_challenge_method"), "S256");
                assert_eq!(param(url, "response_type"), "code");
                let mut c = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
                c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                write!(c,"GET /?state={state}&code=offline HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
                let mut reply = String::new();
                c.read_to_string(&mut reply).unwrap();
                assert!(reply.starts_with("HTTP/1.1 200 "));
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}
fn invoke(l: &Lab, replies: &[Value], privacy: &str) -> (Out, Vec<Value>) {
    l.write("transport.mjs", WIRE);
    l.write(
        "client.json",
        json!({"installed":{"client_id":"offline","client_secret":"stub"}}).to_string(),
    );
    l.write("replies", json!(replies).to_string());
    l.write("calls", "");
    l.write("short.mp4", BODY);
    let hash = format!("{:x}", Sha256::digest(BODY));
    l.write("manifest.json",json!({"channel":CHANNEL,"videos":[{"file":"short.mp4","sha256":hash,
        "title":"Title","description":"Description","privacyStatus":privacy,"status":{"privacyStatus":privacy}}]}).to_string());
    let mut c = l.product("node");
    c.args(["--import", "./transport.mjs"])
        .arg(source().join("scripts/marketing-youtube.mjs"))
        .args(["manifest.json", "client.json", "--private"]);
    let done = AtomicBool::new(false);
    let result = std::thread::scope(|s| {
        let handle = s.spawn(|| browser(&l.repo, &done));
        let out = l.launch(&mut c, &[]);
        done.store(true, Ordering::Release);
        assert_eq!(
            handle.join().unwrap(),
            privacy == "private",
            "{}",
            out.stderr
        );
        out
    });
    let calls = l
        .read("calls")
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    (result, calls)
}
fn check_calls(calls: &[Value], n: usize) {
    assert_eq!(calls.len(), n);
    let expected = [
        ("POST", "https://oauth2.googleapis.com/token"),
        ("GET", "https://www.googleapis.com/youtube/v3/channels"),
        (
            "POST",
            "https://www.googleapis.com/upload/youtube/v3/videos",
        ),
        ("PUT", SESSION),
        ("GET", "https://www.googleapis.com/youtube/v3/videos"),
    ];
    for (i, (c, (method, base))) in calls.iter().zip(expected).enumerate() {
        let url = c["url"].as_str().unwrap();
        assert_eq!(c["method"], method);
        assert_eq!(c["redirect"], "error");
        if i == 3 || i == 0 {
            assert_eq!(url, base);
        } else {
            assert_eq!(url.split('?').next(), Some(base));
        }
        if i != 0 {
            assert_eq!(c["headers"]["authorization"], format!("Bearer {TOKEN}"));
        }
        match i {
            0 => assert!(c["body"].as_str().unwrap().contains("code=offline")),
            1 => assert_eq!(param(url, "mine"), "true"),
            2 => {
                assert_eq!(param(url, "notifySubscribers"), "false");
                assert_eq!(param(url, "uploadType"), "resumable");
                assert_eq!(param(url, "part"), "snippet,status");
                let body: Value = serde_json::from_str(c["body"].as_str().unwrap()).unwrap();
                assert_eq!(
                    body["snippet"],
                    json!({"title":"Title","description":"Description"})
                );
                assert_eq!(
                    body["status"],
                    json!({"privacyStatus":"private","selfDeclaredMadeForKids":false,"containsSyntheticMedia":true})
                );
                assert_eq!(
                    c["headers"]["x-upload-content-length"],
                    BODY.len().to_string()
                );
            }
            3 => assert_eq!(c["body"].as_str().unwrap().as_bytes(), BODY),
            4 => {
                assert_eq!(param(url, "part"), "snippet,status");
                assert_eq!(param(url, "id"), "video-123");
            }
            _ => unreachable!(),
        }
    }
}
fn upload(id: u16) {
    let l = Lab::new();
    let mut replies = [
        json!({"body":{"access_token":TOKEN,"scope":SCOPES}}),
        json!({"body":{"items":[{"id":CHANNEL}]}}),
        json!({"headers":{"location":SESSION}}),
        json!({"status":201,"body":{"id":"video-123"}}),
        json!({"body":{"items":[{"id":"video-123","snippet":{"channelId":CHANNEL},"status":{"privacyStatus":"private"}}]}}),
    ];
    let mut privacy = "private";
    let count = match id {
        1 => 5,
        2 => {
            replies[1]["body"]["items"][0]["id"] = json!("UC_other");
            2
        }
        3 => {
            replies[1]["body"]["items"] = json!([]);
            2
        }
        4 => {
            privacy = "public";
            0
        }
        5 => {
            privacy = "unlisted";
            0
        }
        6 => {
            replies[1] = json!({"status":401,"body":{"error":{}}});
            2
        }
        7 => {
            replies[2] = json!({"status":403,"body":{"error":{}}});
            3
        }
        8 => {
            replies[2] = json!({});
            3
        }
        9 => {
            replies[3] = json!({"status":500,"body":{"error":{}}});
            4
        }
        10 => {
            replies[3]["body"] = json!({});
            4
        }
        11 => {
            replies[4] = json!({"status":500,"body":{"error":{}}});
            5
        }
        12 => {
            replies[4]["body"]["items"] = json!([]);
            5
        }
        13 => {
            replies[4]["body"]["items"][0]["status"]["privacyStatus"] = json!("public");
            5
        }
        14 => {
            replies[4]["body"]["items"][0]["snippet"]["channelId"] = json!("UC_other");
            5
        }
        _ => unreachable!(),
    };
    let (out, calls) = invoke(&l, &replies, privacy);
    check_calls(&calls, count);
    let proof = l.path(&format!("short.mp4.{CHANNEL}.youtube.json"));
    if id == 1 {
        out.ok();
        let record = json_file(&proof);
        assert_eq!(record["id"], "video-123");
        assert_eq!(record["channel"], CHANNEL);
        assert_eq!(record["status"]["privacyStatus"], "private");
        assert!(out.stdout.contains("video-123 private"));
    } else {
        out.fail();
        if count >= 4 {
            assert_eq!(json_file(&proof)["pending"], Value::Null);
            assert!(json_file(&proof).get("id").is_none());
        } else {
            assert!(!proof.exists());
        }
    }
}
pub fn run() {
    let cases = [
        "private receipt",
        "wrong account",
        "empty account",
        "public refused",
        "unlisted refused",
        "account HTTP failure",
        "insert HTTP failure",
        "no upload location",
        "PUT HTTP failure",
        "missing id",
        "verification HTTP failure",
        "missing video",
        "video is public",
        "wrong channel",
    ];
    for (id, name) in (1u16..).zip(cases) {
        scenario(&format!("YouTube {name}"), &[id], || upload(id));
    }
}
