// zero-code json plugin loader for adding custom smart home / http / webhook devices
// drop any *.json manifest in %APPDATA%\roomctl\plugins\ or .\plugins\

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginAction {
    pub id: String,
    pub label: String,
    pub method: String, // "GET" or "POST"
    pub url: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DevicePlugin {
    pub id: String,
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub actions: Vec<PluginAction>,
}

fn plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("plugins"), PathBuf::from("../plugins")];
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("roomctl").join("plugins");
        let _ = std::fs::create_dir_all(&p);
        dirs.push(p);
    }
    dirs
}

pub fn list_plugins() -> Vec<DevicePlugin> {
    let mut out = Vec::new();
    for dir in plugin_dirs() {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(p) = serde_json::from_str::<DevicePlugin>(&text) {
                    if !out.iter().any(|x: &DevicePlugin| x.id == p.id) {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

pub fn list_json() -> String {
    serde_json::to_string(&list_plugins()).unwrap_or_else(|_| "[]".to_string())
}

pub fn run_action(plugin_id: &str, action_id: &str) -> Result<String, String> {
    let plugins = list_plugins();
    let plugin = plugins
        .into_iter()
        .find(|p| p.id == plugin_id)
        .ok_or_else(|| format!("plugin {plugin_id} not found"))?;
    let act = plugin
        .actions
        .into_iter()
        .find(|a| a.id == action_id)
        .ok_or_else(|| format!("action {action_id} not found"))?;
    fire_http(&act.method, &act.url, &act.body)?;
    Ok(format!("{} -> {}", plugin.name, act.label))
}

fn fire_http(method: &str, url: &str, body: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("plugin url must start with http://")?;
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let hp = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let addr: SocketAddr = hp.parse().map_err(|_| format!("invalid host {hp}"))?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("connect {hp}: {e}"))?;
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    let m = if method.eq_ignore_ascii_case("POST") { "POST" } else { "GET" };
    let req = format!(
        "{m} {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}
