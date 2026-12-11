use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://discord.com/api/v9";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9175 Chrome/128.0.6613.186 Electron/32.2.7 Safari/537.36";
const CLIENT_BUILD_NUMBER: u64 = 692354;

const SUPPORTED_TASKS: &[&str] = &[
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "PLAY_ON_DESKTOP",
    "STREAM_ON_DESKTOP",
    "PLAY_ACTIVITY",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestStatus {
    Accepted,
    Completed,
    Expired,
    Available,
}

impl QuestStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Accepted => "Accepted",
            Self::Completed => "Completed",
            Self::Expired => "Expired",
            Self::Available => "Available",
        }
    }

    pub fn sort_rank(self) -> u8 {
        match self {
            Self::Accepted => 0,
            Self::Available => 1,
            Self::Completed => 2,
            Self::Expired => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestKind {
    Video,
    Game,
    Stream,
    Activity,
    Other,
}

impl QuestKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "VIDEO",
            Self::Game => "GAME",
            Self::Stream => "STREAM",
            Self::Activity => "ACTIVITY",
            Self::Other => "OTHER",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    All,
    Accepted,
    Video,
    Available,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeFilter {
    All,
    Video,
    Game,
}

impl TypeFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All Types",
            Self::Video => "Video Only",
            Self::Game => "Game Only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    ActiveFirst,
    ProgressDesc,
    ShortestFirst,
    NameAsc,
}

impl SortMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveFirst => "Active First",
            Self::ProgressDesc => "Progress %",
            Self::ShortestFirst => "Shortest",
            Self::NameAsc => "Name A-Z",
        }
    }
}

#[derive(Clone)]
pub struct QuestItem {
    pub id: String,
    pub name: String,
    pub status: QuestStatus,
    pub task: String,
    pub done: i64,
    pub needed: i64,
    pub app_id: Option<String>,
    pub image_url: Option<String>,
    pub reward_label: Option<String>,
    pub game_title: Option<String>,
    pub publisher: Option<String>,
    pub expires_at: Option<String>,
    pub banner_url: Option<String>,
    pub raw_progress: Option<String>,
}

impl QuestItem {
    pub fn kind(&self) -> QuestKind {
        if self.task.starts_with("WATCH_VIDEO") {
            QuestKind::Video
        } else if self.task == "PLAY_ON_DESKTOP" {
            QuestKind::Game
        } else if self.task == "STREAM_ON_DESKTOP" {
            QuestKind::Stream
        } else if self.task == "PLAY_ACTIVITY" {
            QuestKind::Activity
        } else {
            QuestKind::Other
        }
    }

    pub fn ends_label(&self) -> Option<String> {
        format_end_date(self.expires_at.as_deref()?)
    }

    pub fn is_video(&self) -> bool {
        self.kind() == QuestKind::Video
    }

    pub fn is_runnable(&self) -> bool {
        self.status == QuestStatus::Accepted
    }

    pub fn progress_ratio(&self) -> f32 {
        if self.needed <= 0 {
            0.0
        } else {
            (self.done as f32 / self.needed as f32).clamp(0.0, 1.0)
        }
    }
}

pub fn filter_and_sort_indices(
    quests: &[QuestItem],
    tab: Tab,
    type_filter: TypeFilter,
    sort_mode: SortMode,
    search: &str,
) -> Vec<usize> {
    let query = search.trim().to_lowercase();
    let mut indices: Vec<usize> = quests
        .iter()
        .enumerate()
        .filter(|(_, q)| {
            let tab_match = match tab {
                Tab::All => true,
                Tab::Accepted => q.status == QuestStatus::Accepted,
                Tab::Video => q.is_video(),
                Tab::Available => q.status == QuestStatus::Available,
                Tab::Completed => q.status == QuestStatus::Completed,
            };
            let kind_match = match type_filter {
                TypeFilter::All => true,
                TypeFilter::Video => q.kind() == QuestKind::Video,
                TypeFilter::Game => q.kind() == QuestKind::Game,
            };
            let search_match = query.is_empty() || q.name.to_lowercase().contains(&query);
            tab_match && kind_match && search_match
        })
        .map(|(i, _)| i)
        .collect();

    indices.sort_by(|&a, &b| {
        let qa = &quests[a];
        let qb = &quests[b];
        match sort_mode {
            SortMode::ActiveFirst => qa
                .status
                .sort_rank()
                .cmp(&qb.status.sort_rank())
                .then_with(|| qa.name.to_lowercase().cmp(&qb.name.to_lowercase())),
            SortMode::ProgressDesc => qb
                .progress_ratio()
                .total_cmp(&qa.progress_ratio())
                .then_with(|| qa.status.sort_rank().cmp(&qb.status.sort_rank())),
            SortMode::ShortestFirst => qa
                .needed
                .cmp(&qb.needed)
                .then_with(|| qa.name.to_lowercase().cmp(&qb.name.to_lowercase())),
            SortMode::NameAsc => qa.name.to_lowercase().cmp(&qb.name.to_lowercase()),
        }
    });

    indices
}

pub struct DecodedImage {
    pub quest_id: String,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub enum BgEvent {
    Log(String),
    Error(String),
    QuestsLoaded(Vec<QuestItem>),
    ImageLoaded(DecodedImage),
    ProgressUpdated {
        quest_id: String,
        done: i64,
        completed: bool,
    },
    QuestEnrolled {
        quest_id: String,
    },
    QuestFinished,
}

fn super_properties_header() -> String {
    let payload = json!({
        "os": "Windows",
        "browser": "Discord Client",
        "release_channel": "stable",
        "client_version": "1.0.9175",
        "os_version": "10.0.26100",
        "os_arch": "x64",
        "app_arch": "x64",
        "system_locale": "en-US",
        "browser_user_agent": UA,
        "browser_version": "32.2.7",
        "client_build_number": CLIENT_BUILD_NUMBER,
        "native_build_number": 57000,
        "client_event_source": Value::Null,
    });
    B64.encode(payload.to_string().as_bytes())
}

pub fn build_client(token: &str) -> Result<Client, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("Token cannot be empty.".to_string());
    }
    let mut headers = HeaderMap::new();
    let auth = HeaderValue::from_str(trimmed).map_err(|_| "Invalid token format.".to_string())?;
    let sp = HeaderValue::from_str(&super_properties_header())
        .map_err(|_| "Failed to encode super properties.".to_string())?;
    headers.insert(AUTHORIZATION, auth);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(USER_AGENT, HeaderValue::from_static(UA));
    headers.insert("X-Super-Properties", sp);
    headers.insert("X-Discord-Locale", HeaderValue::from_static("en-US"));

    Client::builder()
        .timeout(Duration::from_secs(15))
        .default_headers(headers)
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

#[cfg(windows)]
fn dpapi_decrypt_b64(encrypted_b64: &str) -> Option<Vec<u8>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let script = "Add-Type -AssemblyName System.Security; \
        $raw=[Console]::In.ReadToEnd().Trim(); \
        $in=[Convert]::FromBase64String($raw); \
        $out=[System.Security.Cryptography.ProtectedData]::Unprotect($in,$null,'CurrentUser'); \
        [Convert]::ToBase64String($out)";

    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;

    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(encrypted_b64.as_bytes()).is_err() {
            return None;
        }
    }

    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let b64_out = String::from_utf8(output.stdout).ok()?;
    B64.decode(b64_out.trim()).ok()
}

#[cfg(not(windows))]
fn dpapi_decrypt_b64(_encrypted_b64: &str) -> Option<Vec<u8>> {
    None
}

pub fn detect_discord_token() -> Option<String> {
    let appdata = env::var("APPDATA").ok()?;
    let variants = [
        "discord",
        "discordcanary",
        "discordptb",
        "discorddevelopment",
    ];

    for dir_name in variants {
        let base = PathBuf::from(&appdata).join(dir_name);
        let local_state_path = base.join("Local State");
        let leveldb_dir = base.join("Local Storage").join("leveldb");
        if !local_state_path.exists() || !leveldb_dir.exists() {
            continue;
        }

        let state_str = match fs::read_to_string(&local_state_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let state_json: Value = match serde_json::from_str(&state_str) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let enc_key_b64 = match state_json["os_crypt"]["encrypted_key"].as_str() {
            Some(k) => k,
            None => continue,
        };
        let enc_key = match B64.decode(enc_key_b64) {
            Ok(k) if k.len() > 5 => k,
            _ => continue,
        };
        let master_key_b64 = B64.encode(&enc_key[5..]);
        let master_key = match dpapi_decrypt_b64(&master_key_b64) {
            Some(k) => k,
            None => continue,
        };
        let cipher = match Aes256Gcm::new_from_slice(&master_key) {
            Ok(c) => c,
            Err(_) => continue,
        };

        if let Ok(entries) = fs::read_dir(&leveldb_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if ext != "ldb" && ext != "log" {
                    continue;
                }
                if let Ok(bytes) = fs::read(&path) {
                    let text = String::from_utf8_lossy(&bytes);
                    for part in text.split("dQw4w9WgXcQ:").skip(1) {
                        let b64_end = part
                            .find(|c: char| {
                                !c.is_ascii_alphanumeric() && c != '+' && c != '/' && c != '='
                            })
                            .unwrap_or(part.len());
                        let b64_str = &part[..b64_end];
                        if let Ok(raw) = B64.decode(b64_str) {
                            if raw.len() > 15 {
                                let nonce = Nonce::from_slice(&raw[3..15]);
                                if let Ok(decrypted) = cipher.decrypt(nonce, &raw[15..]) {
                                    if let Ok(tok) = String::from_utf8(decrypted) {
                                        if tok.contains('.') {
                                            return Some(tok);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn is_expired(quest: &Value) -> bool {
    if let Some(exp) = quest["config"]["expires_at"].as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(exp) {
            return dt.with_timezone(&Utc) <= Utc::now();
        }
    }
    false
}

pub fn format_end_date(rfc3339: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(rfc3339).ok()?;
    Some(dt.with_timezone(&chrono::Local).format("%d/%m").to_string())
}

pub fn pick_quest_image(id: &str, assets: &Value) -> Option<String> {
    pick_asset(
        id,
        assets,
        &[
            "game_tile_dark",
            "game_tile_light",
            "game_tile",
            "hero",
            "quest_bar_hero",
        ],
    )
}

pub fn pick_banner_image(id: &str, assets: &Value) -> Option<String> {
    pick_asset(id, assets, &["hero", "quest_bar_hero"])
}

fn pick_asset(id: &str, assets: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = assets[*key].as_str() {
            if val.is_empty() || val == "PLACEHOLDER" {
                continue;
            }
            if val.starts_with("http://") || val.starts_with("https://") {
                return Some(val.to_string());
            }
            if val.contains('/') {
                return Some(format!("https://cdn.discordapp.com/{val}"));
            }
            return Some(format!("https://cdn.discordapp.com/quests/{id}/{val}"));
        }
    }
    None
}

fn parse_single_quest(q: &Value) -> Option<QuestItem> {
    let id = q["id"].as_str()?.to_string();
    let name = q["config"]["messages"]["quest_name"]
        .as_str()
        .unwrap_or("Unknown")
        .to_string();
    let enrolled = q["user_status"]["enrolled_at"].as_str().is_some();
    let completed = q["user_status"]["completed_at"].as_str().is_some();
    let expired = is_expired(q);

    let status = if completed {
        QuestStatus::Completed
    } else if expired {
        QuestStatus::Expired
    } else if enrolled {
        QuestStatus::Accepted
    } else {
        QuestStatus::Available
    };

    let tc = q["config"]
        .get("task_config_v2")
        .filter(|v| !v.is_null())
        .or_else(|| q["config"].get("task_config").filter(|v| !v.is_null()));

    let mut task_name = String::from("UNKNOWN");
    let mut done = 0;
    let mut needed = 0;
    let mut app_id = None;

    if let Some(tc_val) = tc {
        if let Some(tasks) = tc_val["tasks"].as_object() {
            for &t in SUPPORTED_TASKS {
                if let Some(td) = tasks.get(t) {
                    task_name = t.to_string();
                    needed = td["target"].as_i64().unwrap_or(0);
                    done = q["user_status"]["progress"][t]["value"]
                        .as_i64()
                        .unwrap_or(0);
                    app_id = q["config"]["application"]["id"]
                        .as_str()
                        .or_else(|| td["applications"][0]["id"].as_str())
                        .map(|s| s.to_string());
                    break;
                }
            }
            if task_name == "UNKNOWN" {
                if let Some((k, td)) = tasks.iter().next() {
                    task_name = k.clone();
                    needed = td["target"].as_i64().unwrap_or(0);
                    done = q["user_status"]["progress"][k]["value"]
                        .as_i64()
                        .unwrap_or(0);
                }
            }
        }
    }

    let reward_label = q["config"]["rewards_config"]["rewards"][0]["messages"]["name"]
        .as_str()
        .map(|s| s.to_string());
    let image_url = pick_quest_image(&id, &q["config"]["assets"]);
    let banner_url = pick_banner_image(&id, &q["config"]["assets"]);
    let non_empty = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let game_title = non_empty(&q["config"]["messages"]["game_title"]);
    let publisher = non_empty(&q["config"]["messages"]["game_publisher"]);
    let expires_at = non_empty(&q["config"]["expires_at"]);
    let raw_progress = q["user_status"]["progress"].as_object().map(|_| {
        let mut raw = q["user_status"]["progress"].to_string();
        raw.truncate(400);
        raw
    });

    Some(QuestItem {
        id,
        name,
        status,
        task: task_name,
        done,
        needed,
        app_id,
        image_url,
        reward_label,
        game_title,
        publisher,
        expires_at,
        banner_url,
        raw_progress,
    })
}

pub fn parse_and_merge_quests(primary: Vec<Value>, extra_decisions: Vec<Value>) -> Vec<QuestItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for q in primary.into_iter().chain(extra_decisions) {
        let candidate = if q.get("quest").is_some() && q["quest"].is_object() {
            &q["quest"]
        } else {
            &q
        };
        if let Some(item) = parse_single_quest(candidate) {
            if seen.insert(item.id.clone()) {
                out.push(item);
            }
        }
    }
    out
}

fn send_event(tx: &Sender<BgEvent>, notify: &dyn Fn(), evt: BgEvent) {
    if tx.send(evt).is_ok() {
        notify();
    }
}

fn fetch_decisions(client: &Client) -> Vec<Value> {
    let mut collected = Vec::new();
    for placement in [0, 1] {
        let url = format!(
            "{API_BASE}/quests/get-decisions?placement={placement}&num_decisions_requested=20"
        );
        if let Ok(resp) = client.get(&url).send() {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>() {
                    if let Some(arr) = body["decisions"].as_array() {
                        collected.extend(arr.iter().cloned());
                    }
                    if let Some(arr) = body["quests"].as_array() {
                        collected.extend(arr.iter().cloned());
                    }
                }
            }
        }
    }
    collected
}

pub fn spawn_load_quests(token: String, tx: Sender<BgEvent>, notify: Arc<dyn Fn() + Send + Sync>) {
    thread::spawn(move || {
        send_event(
            &tx,
            notify.as_ref(),
            BgEvent::Log("Fetching quests...".into()),
        );
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                send_event(&tx, notify.as_ref(), BgEvent::Error(e));
                return;
            }
        };

        let resp = match client.get(format!("{API_BASE}/quests/@me")).send() {
            Ok(r) => r,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(format!("Failed to reach Discord API: {e}")),
                );
                return;
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().unwrap_or_default();
            send_event(
                &tx,
                notify.as_ref(),
                BgEvent::Error(format!("Discord returned HTTP {status}: {detail}")),
            );
            return;
        }

        let body: Value = match resp.json() {
            Ok(v) => v,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(format!("Invalid quest payload: {e}")),
                );
                return;
            }
        };

        let primary = body["quests"].as_array().cloned().unwrap_or_default();
        let extra = fetch_decisions(&client);
        for q in primary.iter().chain(extra.iter()) {
            let cand = if q["quest"].is_object() {
                &q["quest"]
            } else {
                q
            };
            let prog = &cand["user_status"]["progress"];
            if prog.is_object() {
                let name = cand["config"]["messages"]["quest_name"]
                    .as_str()
                    .unwrap_or("?");
                let mut raw = prog.to_string();
                raw.truncate(300);
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Log(format!("{name}: raw progress {raw}")),
                );
            }
        }
        let parsed = parse_and_merge_quests(primary, extra);
        let count = parsed.len();
        let mut img_jobs: Vec<(String, String, u32, u32)> = parsed
            .iter()
            .filter_map(|q| {
                q.image_url
                    .as_ref()
                    .map(|u| (q.id.clone(), u.clone(), 112, 112))
            })
            .collect();
        img_jobs.extend(parsed.iter().filter_map(|q| {
            q.banner_url
                .as_ref()
                .map(|u| (format!("{}#banner", q.id), u.clone(), 720, 270))
        }));

        send_event(&tx, notify.as_ref(), BgEvent::QuestsLoaded(parsed));
        send_event(
            &tx,
            notify.as_ref(),
            BgEvent::Log(format!("Loaded {count} quests.")),
        );

        let cdn_client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());

        for (qid, url, max_w, max_h) in img_jobs {
            if let Ok(img_resp) = cdn_client.get(&url).send() {
                if img_resp.status().is_success() {
                    if let Ok(bytes) = img_resp.bytes() {
                        if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                            let thumb = dyn_img.thumbnail(max_w, max_h);
                            let rgba = thumb.to_rgba8();
                            let decoded = DecodedImage {
                                quest_id: qid,
                                width: rgba.width() as usize,
                                height: rgba.height() as usize,
                                rgba: rgba.into_raw(),
                            };
                            send_event(&tx, notify.as_ref(), BgEvent::ImageLoaded(decoded));
                        }
                    }
                }
            }
        }
    });
}

pub fn spawn_enroll_quest(
    token: String,
    quest_id: String,
    quest_name: String,
    tx: Sender<BgEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                send_event(&tx, notify.as_ref(), BgEvent::Error(e));
                return;
            }
        };

        let res = client
            .post(format!("{API_BASE}/quests/{quest_id}/enroll"))
            .json(&json!({ "location": 11, "is_targeted": false }))
            .send();

        match res {
            Ok(r) if r.status().is_success() => {
                send_event(&tx, notify.as_ref(), BgEvent::QuestEnrolled { quest_id });
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Log(format!("Accepted quest: {quest_name}")),
                );
            }
            Ok(r) => {
                let status = r.status();
                let detail = r.text().unwrap_or_default();
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(format!("Enroll failed (HTTP {status}): {detail}")),
                );
            }
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(format!("Enroll request error: {e}")),
                );
            }
        }
    });
}

fn sleep_interruptible(secs: u64, stop_flag: &AtomicBool) -> bool {
    let steps = secs * 4;
    for _ in 0..steps {
        if stop_flag.load(Ordering::Relaxed) {
            return true;
        }
        thread::sleep(Duration::from_millis(250));
    }
    stop_flag.load(Ordering::Relaxed)
}

fn subsec_jitter() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    f64::from(nanos % 1000) / 1000.0
}

fn fetch_server_progress(client: &Client, quest_id: &str) -> Option<i64> {
    let resp = client.get(format!("{API_BASE}/quests/@me")).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().ok()?;
    let items = parse_and_merge_quests(
        body["quests"].as_array().cloned().unwrap_or_default(),
        Vec::new(),
    );
    items.into_iter().find(|q| q.id == quest_id).map(|q| q.done)
}

pub fn spawn_run_quest(
    token: String,
    quest: QuestItem,
    video_speed: u32,
    stop_flag: Arc<AtomicBool>,
    tx: Sender<BgEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    stop_flag.store(false, Ordering::Relaxed);
    thread::spawn(move || {
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                send_event(&tx, notify.as_ref(), BgEvent::Error(e));
                send_event(&tx, notify.as_ref(), BgEvent::QuestFinished);
                return;
            }
        };

        let mut done = match fetch_server_progress(&client, &quest.id) {
            Some(server_done) => {
                if server_done != quest.done {
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::Log(format!(
                            "{}: synced progress from Discord ({} -> {server_done}s).",
                            quest.name, quest.done
                        )),
                    );
                }
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::ProgressUpdated {
                        quest_id: quest.id.clone(),
                        done: server_done,
                        completed: false,
                    },
                );
                server_done
            }
            None => quest.done,
        };
        let needed = quest.needed;
        let clamped_speed = i64::from(video_speed.clamp(1, 5));
        send_event(
            &tx,
            notify.as_ref(),
            BgEvent::Log(format!("Starting {} ({})...", quest.name, quest.task)),
        );

        match quest.task.as_str() {
            "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => {
                let wait_secs = 4_u64;
                let speed = 4_i64 * clamped_speed;
                let mut completed = false;
                loop {
                    if sleep_interruptible(wait_secs, &stop_flag) {
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Stopped {}.", quest.name)),
                        );
                        break;
                    }
                    let ts = done + speed;
                    let send_ts = (ts as f64 + subsec_jitter()).min(needed as f64);
                    match client
                        .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                        .json(&json!({ "timestamp": send_ts }))
                        .send()
                    {
                        Ok(r) if r.status().is_success() => {
                            if let Ok(v) = r.json::<Value>() {
                                completed = v["completed_at"].as_str().is_some();
                            }
                        }
                        Ok(r) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Video progress HTTP {}", r.status())),
                            );
                            break;
                        }
                        Err(e) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Video progress error: {e}")),
                            );
                            break;
                        }
                    }

                    done = ts.min(needed);
                    let is_done = done >= needed;
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::ProgressUpdated {
                            quest_id: quest.id.clone(),
                            done,
                            completed: is_done,
                        },
                    );
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::Log(format!("{}: {done}/{needed}s", quest.name)),
                    );

                    if ts >= needed {
                        if !completed {
                            if let Err(e) = client
                                .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                                .json(&json!({ "timestamp": needed }))
                                .send()
                            {
                                send_event(
                                    &tx,
                                    notify.as_ref(),
                                    BgEvent::Error(format!("Final video ping failed: {e}")),
                                );
                            }
                        }
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Completed {}!", quest.name)),
                        );
                        break;
                    }
                }
            }
            "PLAY_ON_DESKTOP" => {
                let app_id = quest.app_id.clone().unwrap_or_default();
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Stopped {}.", quest.name)),
                        );
                        break;
                    }
                    match client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "application_id": app_id, "terminal": false }))
                        .send()
                    {
                        Ok(r) if r.status().is_success() => {
                            if let Ok(v) = r.json::<Value>() {
                                if let Some(val) =
                                    v["progress"]["PLAY_ON_DESKTOP"]["value"].as_i64()
                                {
                                    done = val;
                                }
                            }
                        }
                        Ok(r) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Heartbeat HTTP {}", r.status())),
                            );
                            break;
                        }
                        Err(e) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Heartbeat error: {e}")),
                            );
                            break;
                        }
                    }

                    let is_done = done >= needed;
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::ProgressUpdated {
                            quest_id: quest.id.clone(),
                            done,
                            completed: is_done,
                        },
                    );
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::Log(format!("{}: {done}/{needed}s", quest.name)),
                    );

                    if is_done {
                        if let Err(e) = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "application_id": app_id, "terminal": true }))
                            .send()
                        {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Terminal heartbeat failed: {e}")),
                            );
                        }
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Completed {}!", quest.name)),
                        );
                        break;
                    }

                    if sleep_interruptible(20, &stop_flag) {
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Stopped {}.", quest.name)),
                        );
                        break;
                    }
                }
            }
            "PLAY_ACTIVITY" => {
                let channels: Value = client
                    .get(format!("{API_BASE}/users/@me/channels"))
                    .send()
                    .and_then(|r| r.json())
                    .unwrap_or(Value::Null);
                let ch_id = channels[0]["id"].as_str().unwrap_or("0");
                let stream_key = format!("call:{ch_id}:1");
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Stopped {}.", quest.name)),
                        );
                        break;
                    }
                    match client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "stream_key": stream_key, "terminal": false }))
                        .send()
                    {
                        Ok(r) if r.status().is_success() => {
                            if let Ok(v) = r.json::<Value>() {
                                if let Some(val) = v["progress"]["PLAY_ACTIVITY"]["value"].as_i64()
                                {
                                    done = val;
                                }
                            }
                        }
                        Ok(r) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Activity heartbeat HTTP {}", r.status())),
                            );
                            break;
                        }
                        Err(e) => {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Activity heartbeat error: {e}")),
                            );
                            break;
                        }
                    }

                    let is_done = done >= needed;
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::ProgressUpdated {
                            quest_id: quest.id.clone(),
                            done,
                            completed: is_done,
                        },
                    );
                    send_event(
                        &tx,
                        notify.as_ref(),
                        BgEvent::Log(format!("{}: {done}/{needed}s", quest.name)),
                    );

                    if is_done {
                        if let Err(e) = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "stream_key": stream_key, "terminal": true }))
                            .send()
                        {
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::Error(format!("Terminal heartbeat failed: {e}")),
                            );
                        }
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Completed {}!", quest.name)),
                        );
                        break;
                    }

                    if sleep_interruptible(20, &stop_flag) {
                        send_event(
                            &tx,
                            notify.as_ref(),
                            BgEvent::Log(format!("Stopped {}.", quest.name)),
                        );
                        break;
                    }
                }
            }
            "STREAM_ON_DESKTOP" => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(
                        "STREAM_ON_DESKTOP requires streaming a window in VC with at least 1 other person."
                            .into(),
                    ),
                );
            }
            other => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Error(format!("Unsupported quest task: {other}")),
                );
            }
        }

        send_event(&tx, notify.as_ref(), BgEvent::QuestFinished);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_video_quest_when_task_config_v2_is_null() {
        let q = json!({
            "id": "12345",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": "Test Video Quest" },
                "assets": {
                    "game_tile": "PLACEHOLDER",
                    "game_tile_dark": "quests/12345/tile.png"
                },
                "task_config_v2": null,
                "task_config": {
                    "tasks": {
                        "WATCH_VIDEO": { "target": 60 }
                    }
                },
                "rewards_config": {
                    "rewards": [{ "messages": { "name": "200 Orbs" } }]
                }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00",
                "completed_at": null,
                "progress": { "WATCH_VIDEO": { "value": 15 } }
            }
        });

        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].task, "WATCH_VIDEO");
        assert!(items[0].is_video());
        assert_eq!(items[0].done, 15);
        assert_eq!(items[0].needed, 60);
        assert_eq!(items[0].status, QuestStatus::Accepted);
        assert_eq!(
            items[0].image_url.as_deref(),
            Some("https://cdn.discordapp.com/quests/12345/tile.png")
        );
        assert_eq!(items[0].reward_label.as_deref(), Some("200 Orbs"));
    }

    #[test]
    fn merges_decisions_without_duplicates() {
        let q1 = json!({
            "id": "111",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": "Primary" },
                "task_config_v2": { "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } } }
            },
            "user_status": null
        });
        let d1 = json!({ "quest": q1.clone() });
        let d2 = json!({
            "quest": {
                "id": "222",
                "config": {
                    "expires_at": "2099-01-01T00:00:00+00:00",
                    "messages": { "quest_name": "Decision Video" },
                    "task_config_v2": { "tasks": { "WATCH_VIDEO": { "target": 58 } } }
                },
                "user_status": null
            }
        });

        let items = parse_and_merge_quests(vec![q1], vec![d1, d2]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].id, "222");
        assert!(items[1].is_video());
    }

    #[test]
    fn rejects_empty_or_invalid_token() {
        assert!(build_client("").is_err());
        assert!(build_client("bad\ntoken").is_err());
    }

    #[test]
    fn filters_and_sorts_by_kind_and_mode() {
        let quests = vec![
            QuestItem {
                id: "1".into(),
                name: "Zeta Game".into(),
                status: QuestStatus::Completed,
                task: "PLAY_ON_DESKTOP".into(),
                done: 900,
                needed: 900,
                app_id: None,
                image_url: None,
                reward_label: None,
                game_title: None,
                publisher: None,
                expires_at: None,
                banner_url: None,
                raw_progress: None,
            },
            QuestItem {
                id: "2".into(),
                name: "Alpha Video".into(),
                status: QuestStatus::Accepted,
                task: "WATCH_VIDEO".into(),
                done: 20,
                needed: 60,
                app_id: None,
                image_url: None,
                reward_label: None,
                game_title: None,
                publisher: None,
                expires_at: None,
                banner_url: None,
                raw_progress: None,
            },
        ];

        let video_only =
            filter_and_sort_indices(&quests, Tab::All, TypeFilter::Video, SortMode::NameAsc, "");
        assert_eq!(video_only, vec![1]);

        let active_first = filter_and_sort_indices(
            &quests,
            Tab::All,
            TypeFilter::All,
            SortMode::ActiveFirst,
            "",
        );
        assert_eq!(active_first, vec![1, 0]);

        let by_name =
            filter_and_sort_indices(&quests, Tab::All, TypeFilter::All, SortMode::NameAsc, "");
        assert_eq!(by_name, vec![1, 0]);
        assert_eq!(quests[0].kind(), QuestKind::Game);
        assert_eq!(quests[1].kind(), QuestKind::Video);
    }

    #[test]
    fn formats_end_date_and_rejects_garbage() {
        let label = format_end_date("2026-12-28T12:00:00+00:00");
        assert_eq!(label.as_deref().map(str::len), Some(5));
        assert_eq!(format_end_date("not a date"), None);
    }
}
