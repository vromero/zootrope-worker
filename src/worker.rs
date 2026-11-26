use reqwest::{Url, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    sync::mpsc::Sender,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct WorkerConfig {
    #[serde(rename = "serverUrl")]
    pub server_url: String,
    pub id: String,
    pub name: String,
    pub token: String,
    pub endpoints: Endpoints,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Endpoints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comfyui: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blender: Option<BlenderEndpoint>,
    #[serde(rename = "workspaceRoot", skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BlenderEndpoint {
    pub host: String,
    pub port: u16,
}

pub struct Settings {
    pub server_url: String,
    pub worker_name: String,
    pub comfy_url: String,
    pub blender_host: String,
    pub blender_port: u16,
    pub workspace_root: String,
}

pub fn load_config(path: &Path) -> Result<WorkerConfig, String> {
    let contents =
        fs::read(path).map_err(|error| format!("Could not read saved pairing: {error}"))?;
    serde_json::from_slice(&contents).map_err(|error| format!("Saved pairing is invalid: {error}"))
}

fn endpoint(raw: &str, label: &str) -> Result<String, String> {
    let url = Url::parse(raw.trim()).map_err(|_| format!("Enter a valid {label} address."))?;
    if !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "The {label} address must be an HTTP or HTTPS URL without credentials, query, or fragment."
        ));
    }
    Ok(url.origin().ascii_serialization())
}

fn endpoints(settings: &Settings) -> Result<Endpoints, String> {
    if settings.blender_host.is_empty()
        || settings.blender_host.len() > 253
        || !settings
            .blender_host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ".:-".contains(ch))
    {
        return Err("Enter a valid Blender bridge host.".into());
    }
    let path = settings.workspace_root.as_bytes();
    let absolute_drive = path.len() >= 3
        && path[0].is_ascii_alphabetic()
        && path[1] == b':'
        && matches!(path[2], b'\\' | b'/');
    let absolute_unc = settings.workspace_root.starts_with("\\\\");
    if settings.workspace_root.len() > 2048 || !(absolute_drive || absolute_unc) {
        return Err(
            "The shared project folder must be an absolute Windows path, such as Z:\\.".into(),
        );
    }
    Ok(Endpoints {
        comfyui: Some(endpoint(&settings.comfy_url, "ComfyUI")?),
        blender: Some(BlenderEndpoint {
            host: settings.blender_host.clone(),
            port: settings.blender_port,
        }),
        workspace_root: Some(settings.workspace_root.clone()),
    })
}

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|error| format!("Could not initialize network access: {error}"))
}

fn request_error(response: reqwest::blocking::Response) -> String {
    let status = response.status();
    let body: Value = response.json().unwrap_or(Value::Null);
    body.get("error")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Zootrope returned {status}."))
}

pub struct BrowserPairing {
    pub url: Url,
    base: String,
    name: String,
    endpoints: Endpoints,
    secret: String,
}

pub fn prepare_pairing(settings: &Settings) -> Result<BrowserPairing, String> {
    let base = endpoint(&settings.server_url, "Zootrope")?;
    let name = settings.worker_name.trim().to_owned();
    if name.is_empty() || name.encode_utf16().count() > 120 {
        return Err("Enter a worker name (up to 120 characters).".into());
    }
    if settings.blender_port == 0 {
        return Err("Blender port must be between 1 and 65535.".into());
    }
    let endpoints = endpoints(settings)?;
    let mut random = [0_u8; 32];
    getrandom::fill(&mut random)
        .map_err(|error| format!("Could not initialize pairing: {error}"))?;
    let secret: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let challenge = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let mut url = Url::parse(&format!("{base}/workers/pair")).map_err(|error| error.to_string())?;
    url.query_pairs_mut()
        .append_pair("challenge", &challenge)
        .append_pair("name", &name);
    Ok(BrowserPairing {
        url,
        base,
        name,
        endpoints,
        secret,
    })
}

pub fn pair(
    pairing: BrowserPairing,
    config_path: &Path,
    cancel: &AtomicBool,
) -> Result<WorkerConfig, String> {
    let capabilities = local_capabilities();
    if capabilities.is_empty() {
        return Err(
            "No local ComfyUI or Blender bridge was detected. Start at least one and retry.".into(),
        );
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(7))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("Could not initialize network access: {error}"))?;
    let BrowserPairing {
        base,
        name,
        endpoints,
        secret,
        ..
    } = pairing;
    let payload = json!({
        "browserSecret": secret,
        "name": name,
        "capabilities": capabilities,
        "endpoints": endpoints,
    });
    let deadline = Instant::now() + Duration::from_secs(600);
    let response = loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Pairing canceled. You can start again from this app.".into());
        }
        if Instant::now() >= deadline {
            return Err("Pairing timed out. Open a new pairing page to try again.".into());
        }
        let response = client
            .post(format!("{base}/api/workers/pair"))
            .json(&payload)
            .send()
            .map_err(|error| format!("Could not reach Zootrope: {error}"))?;
        if response.status() != reqwest::StatusCode::CONFLICT {
            break response;
        }
        for _ in 0..10 {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
    };
    if !response.status().is_success() {
        return Err(request_error(response));
    }
    let body: Value = response
        .json()
        .map_err(|error| format!("Zootrope sent an invalid pairing response: {error}"))?;
    let config = WorkerConfig {
        server_url: base,
        id: body["id"]
            .as_str()
            .ok_or("Zootrope did not return a worker ID.")?
            .to_owned(),
        name: body["name"].as_str().unwrap_or(&name).to_owned(),
        token: body["token"]
            .as_str()
            .ok_or("Zootrope did not return a worker token.")?
            .to_owned(),
        endpoints,
    };
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create settings folder: {error}"))?;
    }
    fs::write(
        config_path,
        serde_json::to_vec_pretty(&config).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("Could not save pairing: {error}"))?;
    Ok(config)
}

fn local_capabilities() -> Vec<&'static str> {
    let client = local_client();
    probe_local(client.as_ref()).0
}

fn local_client() -> Option<Client> {
    Client::builder()
        .timeout(Duration::from_millis(1800))
        .build()
        .ok()
}

fn comfy_json(client: &Client, route: &str) -> Option<Value> {
    client
        .get(format!("http://127.0.0.1:8188{route}"))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()
}

fn probe_local(client: Option<&Client>) -> (Vec<&'static str>, Option<Value>) {
    let mut capabilities = Vec::new();
    let stats = client
        .and_then(|client| comfy_json(client, "/system_stats"))
        .filter(|body| {
            body.get("system").is_some() && body.get("devices").is_some_and(Value::is_array)
        });
    if stats.is_some() {
        capabilities.push("comfyui");
    }
    if tcp_available("127.0.0.1", 9876, Duration::from_millis(800)) {
        capabilities.push("blender");
    }
    (capabilities, stats)
}

fn tcp_available(host: &str, port: u16, timeout: Duration) -> bool {
    let Some(address) = (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| addresses.next())
    else {
        return false;
    };
    TcpStream::connect_timeout(&address, timeout).is_ok()
}

fn filtered_endpoints(saved: &Endpoints, capabilities: &[&str]) -> Endpoints {
    let has_blender = capabilities.contains(&"blender");
    Endpoints {
        comfyui: capabilities
            .contains(&"comfyui")
            .then(|| saved.comfyui.clone())
            .flatten(),
        blender: has_blender.then(|| saved.blender.clone()).flatten(),
        workspace_root: has_blender.then(|| saved.workspace_root.clone()).flatten(),
    }
}

pub struct Snapshot {
    pub comfyui: bool,
    pub blender: bool,
    pub queue: Option<(usize, usize)>,
    pub gpu_memory: Option<(u64, u64)>,
    pub heartbeat: Result<(), String>,
}

fn gpu_memory(stats: &Value) -> Option<(u64, u64)> {
    stats["devices"].as_array()?.iter().find_map(|device| {
        if device["type"].as_str()? == "cpu" {
            return None;
        }
        let total = device["vram_total"].as_u64()?;
        let free = device["vram_free"].as_u64()?;
        (total > 0 && free <= total).then(|| (total - free, total))
    })
}

pub fn run(
    config: WorkerConfig,
    stop: Arc<AtomicBool>,
    updates: Sender<Snapshot>,
) -> Result<(), String> {
    let client = client()?;
    let local = local_client();
    while !stop.load(Ordering::Relaxed) {
        let cycle_start = Instant::now();
        let (capabilities, stats) = probe_local(local.as_ref());
        let body = json!({
            "capabilities": capabilities,
            "endpoints": filtered_endpoints(&config.endpoints, &capabilities),
        });
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let heartbeat = client
            .post(format!("{}/api/workers/heartbeat", config.server_url))
            .bearer_auth(&config.token)
            .json(&body)
            .send()
            .map_err(|error| format!("Could not reach Zootrope: {error}"))
            .and_then(|response| {
                if response.status().is_success() {
                    Ok(())
                } else {
                    Err(request_error(response))
                }
            });
        let queue = local
            .as_ref()
            .filter(|_| stats.is_some() && !stop.load(Ordering::Relaxed))
            .and_then(|client| {
                let body = comfy_json(client, "/queue")?;
                Some((
                    body["queue_running"].as_array()?.len(),
                    body["queue_pending"].as_array()?.len(),
                ))
            });
        if updates
            .send(Snapshot {
                comfyui: capabilities.contains(&"comfyui"),
                blender: capabilities.contains(&"blender"),
                queue,
                gpu_memory: stats.as_ref().and_then(gpu_memory),
                heartbeat,
            })
            .is_err()
        {
            break;
        }
        while cycle_start.elapsed() < Duration::from_secs(15) && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}
