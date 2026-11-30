//! Test-only: serves the Tauri commands over HTTP so the Svelte UI can run in
//! a normal browser against the real Rust engine. POST /<command> with the
//! invoke args as JSON.

use retoucan_lib::{commands, engine};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

fn s(a: &Value, k: &str) -> String {
    a.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}
fn os(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).map(String::from)
}
fn vs(a: &Value, k: &str) -> Vec<String> {
    serde_json::from_value(a.get(k).cloned().unwrap_or(json!([]))).unwrap_or_default()
}
fn ok<T: serde::Serialize>(r: Result<T, String>) -> Result<Value, String> {
    r.map(|v| serde_json::to_value(v).unwrap())
}

fn dispatch(cmd: &str, a: &Value) -> Result<Value, String> {
    use tauri::async_runtime::block_on;
    match cmd {
        "get_config" => ok(Ok(commands::get_config())),
        "save_config" => ok(commands::save_config(serde_json::from_value(a["config"].clone()).map_err(|e| e.to_string())?)),
        "list_styles" => ok(Ok(commands::list_styles())),
        "delete_style" => ok(commands::delete_style(s(a, "id"))),
        "train_style" => ok(engine::train_style(std::path::Path::new(&s(a, "catalog")), &s(a, "name"), &|_| {}).map_err(|e| e.to_string())),
        "list_looks" => ok(Ok(commands::list_looks())),
        "presets_folder" => ok(Ok(commands::presets_folder())),
        "look_params" => ok(commands::look_params(s(a, "path"))),
        "lightroom_state" => ok(Ok(commands::lightroom_state())),
        "install_plugin" => ok(commands::install_plugin()),
        "retouch_options" => ok(Ok(commands::retouch_options())),
        "sample_photos" => ok(block_on(commands::sample_photos(os(a, "style"), a["count"].as_u64().unwrap_or(10) as usize))),
        "load_preview" => ok(block_on(commands::load_preview(s(a, "path"), a["maxEdge"].as_u64().unwrap_or(800) as u32))),
        "predict_one" => ok(block_on(commands::predict_one(s(a, "path"), os(a, "style")))),
        "edit_selection" => ok(block_on(commands::edit_selection())),
        "job_status" => ok(Ok(commands::job_status(s(a, "id")))),
        "mcp_command" => ok(Ok(std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("retoucan").to_string_lossy().to_string())),
        "catalog_photos" => ok(block_on(commands::catalog_photos(os(a, "catalog")))),
        "thumbnail" => ok(block_on(commands::thumbnail(s(a, "path")))),
        "edit_photos" => ok(block_on(commands::edit_photos(vs(a, "paths"), os(a, "collection")))),
        "photo_action" => ok(commands::photo_action(s(a, "action"), vs(a, "paths"))),
        _ => Err(format!("unknown command {cmd}")),
    }
}

fn main() {
    let l = TcpListener::bind("127.0.0.1:7878").unwrap();
    eprintln!("bridge on :7878");
    for stream in l.incoming().flatten() {
        std::thread::spawn(move || {
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).ok();
            let path = line.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
            let mut len = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).ok();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).ok();
            let args: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
            let (code, out) = if line.starts_with("OPTIONS") {
                (200, Value::Null)
            } else {
                match dispatch(&path, &args) {
                    Ok(v) => (200, v),
                    Err(e) => (500, Value::String(e)),
                }
            };
            eprintln!("{code} {path}");
            let b = serde_json::to_vec(&out).unwrap();
            let mut w = stream;
            let _ = write!(
                w,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                b.len()
            );
            let _ = w.write_all(&b);
        });
    }
}
