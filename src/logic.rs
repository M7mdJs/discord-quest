use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{
    engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD},
    Engine as _,
};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Proxy;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://discord.com/api/v9";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9175 Chrome/128.0.6613.186 Electron/32.2.7 Safari/537.36";
const CLIENT_BUILD_NUMBER: u64 = 692354;

const SUPPORTED_TASKS: &[&str] = &[
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "PLAY_ON_DESKTOP",
    "PLAY_ON_DESKTOP_V2",
    "STREAM_ON_DESKTOP",
    "PLAY_ACTIVITY",
];

pub const LOCALES: &[(&str, &str)] = &[
    ("en-US", "English (US)"),
    ("en-GB", "English (UK)"),
    ("de", "Deutsch"),
    ("fr", "Fran\u{00e7}ais"),
    ("es-ES", "Espa\u{00f1}ol"),
    ("pt-BR", "Portugu\u{00ea}s (BR)"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("tr", "T\u{00fc}rk\u{00e7}e"),
    ("ar", "Arabic"),
];

#[derive(Debug, Clone)]
pub struct NetworkConfig {
    pub proxy_url: String,
    pub locale: String,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            proxy_url: String::new(),
            locale: "en-US".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedToken {
    pub label: String,
    pub token: String,
}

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabCounts {
    pub all: usize,
    pub accepted: usize,
    pub video: usize,
    pub available: usize,
    pub completed: usize,
    pub runnable: usize,
}

pub fn compute_tab_counts(quests: &[QuestItem], hide_expired: bool) -> TabCounts {
    let mut counts = TabCounts::default();
    for q in quests {
        if hide_expired && q.status == QuestStatus::Expired {
            continue;
        }
        counts.all += 1;
        if q.is_video() {
            counts.video += 1;
        }
        if q.is_runnable() {
            counts.runnable += 1;
        }
        match q.status {
            QuestStatus::Accepted => counts.accepted += 1,
            QuestStatus::Available => counts.available += 1,
            QuestStatus::Completed => counts.completed += 1,
            QuestStatus::Expired => {}
        }
    }
    counts
}

#[derive(Clone)]
pub struct QuestItem {
    pub id: String,
    pub name: String,
    pub status: QuestStatus,
    pub claimed: bool,
    pub is_new: bool,
    pub task: String,
    pub done: i64,
    pub needed: i64,
    pub app_id: Option<String>,
    pub image_url: Option<String>,
    pub reward_label: Option<String>,
    pub game_title: Option<String>,
    pub publisher: Option<String>,
    pub expires_at: Option<String>,
    pub enrolled_at: Option<String>,
    pub banner_url: Option<String>,
    pub raw_progress: Option<String>,
}

impl QuestItem {
    pub fn kind(&self) -> QuestKind {
        if self.task.starts_with("WATCH_VIDEO") {
            QuestKind::Video
        } else if matches!(
            self.task.as_str(),
            "PLAY_ON_DESKTOP" | "PLAY_ON_DESKTOP_V2" | "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION"
        ) {
            QuestKind::Game
        } else if self.task == "STREAM_ON_DESKTOP" {
            QuestKind::Stream
        } else if self.task == "PLAY_ACTIVITY" || self.task == "ACHIEVEMENT_IN_ACTIVITY" {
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
            && matches!(
                self.task.as_str(),
                "WATCH_VIDEO"
                    | "WATCH_VIDEO_ON_MOBILE"
                    | "PLAY_ON_DESKTOP"
                    | "PLAY_ON_DESKTOP_V2"
                    | "PLAY_ACTIVITY"
            )
    }

    pub fn is_console_only(&self) -> bool {
        matches!(self.task.as_str(), "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION")
    }

    pub fn non_runnable_hint(&self) -> &'static str {
        match self.task.as_str() {
            "ACHIEVEMENT_IN_ACTIVITY" => "Complete in Discord Activity",
            "STREAM_ON_DESKTOP" => "Stream in VC to complete",
            "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION" => "Complete on Console",
            _ => "Complete in Discord",
        }
    }

    pub fn is_activity_achievement(&self) -> bool {
        self.task == "ACHIEVEMENT_IN_ACTIVITY"
    }

    pub fn can_claim(&self) -> bool {
        self.status == QuestStatus::Completed && !self.claimed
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
    hide_expired: bool,
    search: &str,
) -> Vec<usize> {
    let query = search.trim().to_lowercase();
    let mut indices: Vec<usize> = quests
        .iter()
        .enumerate()
        .filter(|(_, q)| {
            if hide_expired && q.status == QuestStatus::Expired {
                return false;
            }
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
            let search_match = query.is_empty()
                || q.name.to_lowercase().contains(&query)
                || q.game_title
                    .as_deref()
                    .is_some_and(|g| g.to_lowercase().contains(&query));
            tab_match && kind_match && search_match
        })
        .map(|(i, _)| i)
        .collect();

    indices.sort_by(|&a, &b| {
        let qa = &quests[a];
        let qb = &quests[b];
        match sort_mode {
            SortMode::ActiveFirst => qb
                .is_new
                .cmp(&qa.is_new)
                .then_with(|| qa.status.sort_rank().cmp(&qb.status.sort_rank()))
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
    QuestsLoaded {
        load_id: u64,
        items: Vec<QuestItem>,
    },
    LoadFailed {
        load_id: u64,
        error: String,
    },
    ImageLoaded {
        load_id: u64,
        image: DecodedImage,
    },
    QuestStarted {
        run_id: u64,
        quest_id: String,
    },
    ProgressUpdated {
        run_id: u64,
        quest_id: String,
        done: i64,
        completed: bool,
    },
    QuestEnrolled {
        quest_id: String,
    },
    EnrollFailed {
        quest_id: String,
        error: String,
    },
    RewardClaimed {
        quest_id: String,
    },
    ClaimFailed {
        quest_id: String,
        error: String,
    },
    QuestFinished {
        run_id: u64,
    },
}

fn super_properties_header(locale: &str) -> String {
    let payload = json!({
        "os": "Windows",
        "browser": "Discord Client",
        "release_channel": "stable",
        "client_version": "1.0.9175",
        "os_version": "10.0.26100",
        "os_arch": "x64",
        "app_arch": "x64",
        "system_locale": locale,
        "browser_user_agent": UA,
        "browser_version": "32.2.7",
        "client_build_number": CLIENT_BUILD_NUMBER,
        "native_build_number": 57000,
        "client_event_source": Value::Null,
    });
    B64.encode(payload.to_string().as_bytes())
}

pub fn build_client(token: &str, net: &NetworkConfig) -> Result<Client, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("Token cannot be empty.".to_string());
    }
    let locale = if net.locale.trim().is_empty() {
        "en-US"
    } else {
        net.locale.trim()
    };
    let mut headers = HeaderMap::new();
    let auth = HeaderValue::from_str(trimmed).map_err(|_| "Invalid token format.".to_string())?;
    let sp = HeaderValue::from_str(&super_properties_header(locale))
        .map_err(|_| "Failed to encode super properties.".to_string())?;
    let loc_hdr = HeaderValue::from_str(locale).map_err(|_| "Invalid locale value.".to_string())?;
    headers.insert(AUTHORIZATION, auth);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(USER_AGENT, HeaderValue::from_static(UA));
    headers.insert("X-Super-Properties", sp);
    headers.insert("X-Discord-Locale", loc_hdr);

    let mut builder = Client::builder()
        .timeout(Duration::from_secs(15))
        .default_headers(headers);

    let proxy_trimmed = net.proxy_url.trim();
    if !proxy_trimmed.is_empty() {
        let proxy = Proxy::all(proxy_trimmed).map_err(|e| format!("Invalid proxy URL: {e}"))?;
        builder = builder.proxy(proxy);
    }

    builder
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

fn build_cdn_client(net: &NetworkConfig) -> Client {
    let mut builder = Client::builder().timeout(Duration::from_secs(10));
    let proxy_trimmed = net.proxy_url.trim();
    let proxy = (!proxy_trimmed.is_empty())
        .then(|| Proxy::all(proxy_trimmed).ok())
        .flatten();
    if let Some(p) = proxy {
        builder = builder.proxy(p);
    }
    builder.build().unwrap_or_else(|_| Client::new())
}

#[cfg(windows)]
fn dpapi_decrypt_b64(encrypted_b64: &str) -> Option<Vec<u8>> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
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

fn token_user_suffix(token: &str) -> Option<String> {
    let first = token.split('.').next()?.trim();
    let decoded = URL_SAFE_NO_PAD
        .decode(first.trim_end_matches('='))
        .or_else(|_| B64.decode(first))
        .ok()?;
    let uid = String::from_utf8(decoded).ok()?;
    if !uid.chars().all(|c| c.is_ascii_digit()) || uid.len() < 5 {
        return None;
    }
    let tail_start = uid.len().saturating_sub(4);
    Some(uid[tail_start..].to_string())
}

pub fn disambiguate_detected_tokens(mut tokens: Vec<DetectedToken>) -> Vec<DetectedToken> {
    let mut label_counts: HashMap<String, usize> = HashMap::new();
    for item in &mut tokens {
        if let Some(suffix) = token_user_suffix(&item.token) {
            item.label = format!("{} (..{suffix})", item.label);
        }
        *label_counts.entry(item.label.clone()).or_insert(0) += 1;
    }

    let mut seen_index: HashMap<String, usize> = HashMap::new();
    for item in &mut tokens {
        if label_counts.get(&item.label).copied().unwrap_or(0) > 1 {
            let idx = seen_index.entry(item.label.clone()).or_insert(0);
            *idx += 1;
            item.label = format!("{} #{idx}", item.label);
        }
    }
    tokens
}

pub fn detect_all_discord_tokens() -> Vec<DetectedToken> {
    let mut found = Vec::new();
    let mut seen_tokens = HashSet::new();
    let Ok(appdata) = env::var("APPDATA") else {
        return found;
    };
    let variants = [
        ("discord", "Discord"),
        ("discordcanary", "Discord Canary"),
        ("discordptb", "Discord PTB"),
        ("discorddevelopment", "Discord Development"),
    ];

    for (dir_name, label) in variants {
        let base = PathBuf::from(&appdata).join(dir_name);
        let local_state_path = base.join("Local State");
        let leveldb_dir = base.join("Local Storage").join("leveldb");
        if !local_state_path.exists() || !leveldb_dir.exists() {
            continue;
        }

        let Ok(state_str) = fs::read_to_string(&local_state_path) else {
            continue;
        };
        let Ok(state_json) = serde_json::from_str::<Value>(&state_str) else {
            continue;
        };
        let Some(enc_key_b64) = state_json["os_crypt"]["encrypted_key"].as_str() else {
            continue;
        };
        let Ok(enc_key) = B64.decode(enc_key_b64) else {
            continue;
        };
        if enc_key.len() <= 5 {
            continue;
        }
        let master_key_b64 = B64.encode(&enc_key[5..]);
        let Some(master_key) = dpapi_decrypt_b64(&master_key_b64) else {
            continue;
        };
        let Ok(cipher) = Aes256Gcm::new_from_slice(&master_key) else {
            continue;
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
                                        let trimmed = tok.trim().to_string();
                                        if trimmed.split('.').count() == 3
                                            && seen_tokens.insert(trimmed.clone())
                                        {
                                            found.push(DetectedToken {
                                                label: label.to_string(),
                                                token: trimmed,
                                            });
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
    disambiguate_detected_tokens(found)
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

fn json_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f.floor() as i64)
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => {
            let mut out = s[..byte_idx].to_string();
            out.push_str("...");
            out
        }
        None => s.to_string(),
    }
}

fn parse_single_quest(q: &Value) -> Option<QuestItem> {
    let id = q["id"].as_str()?.to_string();
    let name = q["config"]["messages"]["quest_name"]
        .as_str()
        .unwrap_or("Unknown")
        .to_string();
    let enrolled = q["user_status"]["enrolled_at"].as_str().is_some();
    let completed = q["user_status"]["completed_at"].as_str().is_some();
    let claimed = q["user_status"]["claimed_at"].as_str().is_some();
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

    let task_maps: Vec<&serde_json::Map<String, Value>> = ["task_config", "task_config_v2"]
        .into_iter()
        .filter_map(|key| q["config"].get(key))
        .filter(|v| !v.is_null())
        .filter_map(|v| v["tasks"].as_object())
        .collect();

    let mut task_name = String::from("UNKNOWN");
    let mut done = 0;
    let mut needed = 0;
    let mut app_id = None;

    'search: for tasks in &task_maps {
        for &t in SUPPORTED_TASKS {
            if let Some(td) = tasks.get(t) {
                task_name = t.to_string();
                needed = json_i64(&td["target"]).unwrap_or(0);
                done = json_i64(&q["user_status"]["progress"][t]["value"])
                    .or_else(|| json_i64(&q["user_status"]["stream_progress_seconds"]))
                    .unwrap_or(0);
                app_id = q["config"]["application"]["id"]
                    .as_str()
                    .or_else(|| td["applications"][0]["id"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                break 'search;
            }
        }
    }
    if task_name == "UNKNOWN" {
        if let Some((k, td)) = task_maps.iter().find_map(|tasks| tasks.iter().next()) {
            task_name = k.clone();
            needed = json_i64(&td["target"]).unwrap_or(0);
            done = json_i64(&q["user_status"]["progress"][k]["value"])
                .or_else(|| json_i64(&q["user_status"]["stream_progress_seconds"]))
                .unwrap_or(0);
            app_id = q["config"]["application"]["id"]
                .as_str()
                .or_else(|| td["applications"][0]["id"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string);
        }
    }

    let reward_label = q["config"]["rewards_config"]["rewards"][0]["messages"]["name"]
        .as_str()
        .map(str::to_string);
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
    let enrolled_at = non_empty(&q["user_status"]["enrolled_at"]);
    let raw_progress = q["user_status"]["progress"]
        .as_object()
        .map(|_| truncate_chars(&q["user_status"]["progress"].to_string(), 400));

    Some(QuestItem {
        id,
        name,
        status,
        claimed,
        is_new: false,
        task: task_name,
        done,
        needed,
        app_id,
        image_url,
        reward_label,
        game_title,
        publisher,
        expires_at,
        enrolled_at,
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

pub struct LoadQuestsJob {
    pub load_id: u64,
    pub token: String,
    pub net: NetworkConfig,
    pub prev_ids: HashSet<String>,
    pub cached_textures: HashSet<String>,
}

pub fn spawn_load_quests(
    job: LoadQuestsJob,
    tx: Sender<BgEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let LoadQuestsJob {
            load_id,
            token,
            net,
            prev_ids,
            cached_textures,
        } = job;
        send_event(
            &tx,
            notify.as_ref(),
            BgEvent::Log(format!("Fetching quests (locale {})...", net.locale)),
        );
        let client = match build_client(&token, &net) {
            Ok(c) => c,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::LoadFailed { load_id, error: e },
                );
                return;
            }
        };

        let resp = match client.get(format!("{API_BASE}/quests/@me")).send() {
            Ok(r) => r,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::LoadFailed {
                        load_id,
                        error: format!("Failed to reach Discord API: {e}"),
                    },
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
                BgEvent::LoadFailed {
                    load_id,
                    error: format!("Discord returned HTTP {status}: {detail}"),
                },
            );
            return;
        }

        let body: Value = match resp.json() {
            Ok(v) => v,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::LoadFailed {
                        load_id,
                        error: format!("Invalid quest payload: {e}"),
                    },
                );
                return;
            }
        };

        let primary = body["quests"].as_array().cloned().unwrap_or_default();
        let extra = fetch_decisions(&client);
        let mut parsed = parse_and_merge_quests(primary, extra);
        let mut new_count = 0_usize;
        if !prev_ids.is_empty() {
            for item in &mut parsed {
                if !prev_ids.contains(&item.id) {
                    item.is_new = true;
                    new_count += 1;
                }
            }
        }

        let count = parsed.len();
        let mut img_jobs: Vec<(String, String, u32, u32)> = parsed
            .iter()
            .filter(|q| !cached_textures.contains(&q.id))
            .filter_map(|q| {
                q.image_url
                    .as_ref()
                    .map(|u| (q.id.clone(), u.clone(), 112, 112))
            })
            .collect();
        img_jobs.extend(parsed.iter().filter_map(|q| {
            let key = format!("{}#banner", q.id);
            if cached_textures.contains(&key) {
                return None;
            }
            q.banner_url.as_ref().map(|u| (key, u.clone(), 720, 270))
        }));

        send_event(
            &tx,
            notify.as_ref(),
            BgEvent::QuestsLoaded {
                load_id,
                items: parsed,
            },
        );
        let summary = if new_count > 0 {
            format!("Loaded {count} quests ({new_count} new from region/refresh).")
        } else {
            format!("Loaded {count} quests.")
        };
        send_event(&tx, notify.as_ref(), BgEvent::Log(summary));

        if img_jobs.is_empty() {
            return;
        }

        let cdn_client = build_cdn_client(&net);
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
                            send_event(
                                &tx,
                                notify.as_ref(),
                                BgEvent::ImageLoaded {
                                    load_id,
                                    image: decoded,
                                },
                            );
                        }
                    }
                }
            }
        }
    });
}

fn format_api_error(
    action: &str,
    quest_name: &str,
    status: reqwest::StatusCode,
    detail: &str,
) -> String {
    if detail.contains("captcha-required") {
        format!(
            "{quest_name}: Discord requires an hCaptcha check for {action} — please complete it directly inside Discord."
        )
    } else {
        format!("{action} failed (HTTP {status}): {detail}")
    }
}

pub fn spawn_enroll_quest(
    token: String,
    net: NetworkConfig,
    quest_id: String,
    quest_name: String,
    tx: Sender<BgEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let client = match build_client(&token, &net) {
            Ok(c) => c,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::EnrollFailed { quest_id, error: e },
                );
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
                    BgEvent::EnrollFailed {
                        quest_id,
                        error: format_api_error("Enroll", &quest_name, status, &detail),
                    },
                );
            }
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::EnrollFailed {
                        quest_id,
                        error: format!("Enroll request error: {e}"),
                    },
                );
            }
        }
    });
}

pub fn spawn_claim_reward(
    token: String,
    net: NetworkConfig,
    quest_id: String,
    quest_name: String,
    tx: Sender<BgEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let client = match build_client(&token, &net) {
            Ok(c) => c,
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::ClaimFailed { quest_id, error: e },
                );
                return;
            }
        };

        let res = client
            .post(format!("{API_BASE}/quests/{quest_id}/claim-reward"))
            .json(&json!({ "platform": 0, "location": 11 }))
            .send();

        match res {
            Ok(r) if r.status().is_success() => {
                send_event(&tx, notify.as_ref(), BgEvent::RewardClaimed { quest_id });
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::Log(format!("Claimed reward for {quest_name}!")),
                );
            }
            Ok(r) => {
                let status = r.status();
                let detail = r.text().unwrap_or_default();
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::ClaimFailed {
                        quest_id,
                        error: format_api_error("Claim", &quest_name, status, &detail),
                    },
                );
            }
            Err(e) => {
                send_event(
                    &tx,
                    notify.as_ref(),
                    BgEvent::ClaimFailed {
                        quest_id,
                        error: format!("Claim request error: {e}"),
                    },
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
    let primary = body["quests"].as_array().cloned().unwrap_or_default();
    let extra = fetch_decisions(client);
    let items = parse_and_merge_quests(primary, extra);
    items.into_iter().find(|q| q.id == quest_id).map(|q| q.done)
}

pub fn compute_video_step(
    done: i64,
    needed: i64,
    elapsed_since_enroll: i64,
    clock_skew_penalty: i64,
    step_target: i64,
    throttled: bool,
) -> Option<i64> {
    if done >= needed {
        return Some(0);
    }
    let cap = (elapsed_since_enroll + 8 - clock_skew_penalty).max(0);
    let room = cap - done;
    if room <= 0 {
        return None;
    }
    let max_step = if throttled { 2 } else { step_target };
    Some(room.min(max_step).max(1))
}

fn parse_retry_after_secs(detail: &str) -> u64 {
    serde_json::from_str::<Value>(detail)
        .ok()
        .and_then(|v| v["retry_after"].as_f64())
        .filter(|f| f.is_finite() && *f > 0.0)
        .map(|f| (f.ceil() as u64).clamp(1, 30))
        .unwrap_or(5)
}

fn resolve_activity_channel_id(client: &Client) -> Option<String> {
    if let Ok(resp) = client.get(format!("{API_BASE}/users/@me/channels")).send() {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Value>() {
                if let Some(id) = arr
                    .as_array()
                    .and_then(|list| list.iter().find_map(|c| c["id"].as_str()))
                    .filter(|s| !s.is_empty())
                {
                    return Some(id.to_string());
                }
            }
        }
    }

    let guilds_resp = client
        .get(format!("{API_BASE}/users/@me/guilds"))
        .send()
        .ok()?;
    if !guilds_resp.status().is_success() {
        return None;
    }
    let guilds: Value = guilds_resp.json().ok()?;
    for g in guilds.as_array()?.iter().take(5) {
        let Some(gid) = g["id"].as_str() else {
            continue;
        };
        let Ok(ch_resp) = client
            .get(format!("{API_BASE}/guilds/{gid}/channels"))
            .send()
        else {
            continue;
        };
        if !ch_resp.status().is_success() {
            continue;
        }
        let Ok(ch_list) = ch_resp.json::<Value>() else {
            continue;
        };
        let Some(channels) = ch_list.as_array() else {
            continue;
        };
        if let Some(voice_id) = channels
            .iter()
            .find(|c| c["type"].as_u64() == Some(2))
            .and_then(|c| c["id"].as_str())
        {
            return Some(voice_id.to_string());
        }
        if let Some(any_id) = channels.iter().find_map(|c| c["id"].as_str()) {
            return Some(any_id.to_string());
        }
    }
    None
}

fn run_single_quest(
    run_id: u64,
    client: &Client,
    quest: &QuestItem,
    video_speed: u32,
    stop_flag: &AtomicBool,
    tx: &Sender<BgEvent>,
    notify: &dyn Fn(),
) -> bool {
    send_event(
        tx,
        notify,
        BgEvent::QuestStarted {
            run_id,
            quest_id: quest.id.clone(),
        },
    );

    let mut done = match fetch_server_progress(client, &quest.id) {
        Some(server_done) => {
            if server_done != quest.done {
                send_event(
                    tx,
                    notify,
                    BgEvent::Log(format!(
                        "{}: synced progress from Discord ({} -> {server_done}s).",
                        quest.name, quest.done
                    )),
                );
            }
            send_event(
                tx,
                notify,
                BgEvent::ProgressUpdated {
                    run_id,
                    quest_id: quest.id.clone(),
                    done: server_done,
                    completed: server_done >= quest.needed && quest.needed > 0,
                },
            );
            server_done
        }
        None => quest.done,
    };

    let needed = quest.needed;
    if needed <= 0 {
        send_event(
            tx,
            notify,
            BgEvent::Error(format!(
                "{}: invalid quest target duration ({needed}).",
                quest.name
            )),
        );
        return false;
    }
    if done >= needed {
        send_event(
            tx,
            notify,
            BgEvent::Log(format!("{} is already at 100%.", quest.name)),
        );
        return true;
    }

    let clamped_speed = i64::from(video_speed.clamp(1, 5));
    send_event(
        tx,
        notify,
        BgEvent::Log(format!("Starting {} ({})...", quest.name, quest.task)),
    );

    match quest.task.as_str() {
        "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => {
            let (step_target, wait_secs) = match clamped_speed {
                1 => (1_i64, 1_u64),
                2 => (3_i64, 1_u64),
                3 => (5_i64, 1_u64),
                4 => (6_i64, 1_u64),
                _ => (7_i64, 1_u64),
            };
            let enrolled_dt = quest
                .enrolled_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let runner_start = Instant::now();
            let base_done = done;
            let mut completed = false;
            let mut retries_400 = 0_u8;
            let mut clock_skew_penalty = 0_i64;

            loop {
                if done >= needed {
                    break;
                }

                let elapsed_before = match enrolled_dt {
                    Some(dt) => (Utc::now() - dt).num_seconds().max(0),
                    None => {
                        base_done
                            + i64::try_from(runner_start.elapsed().as_secs()).unwrap_or(i64::MAX)
                    }
                };
                if compute_video_step(
                    done,
                    needed,
                    elapsed_before,
                    clock_skew_penalty,
                    step_target,
                    retries_400 > 0,
                )
                .is_none()
                {
                    if sleep_interruptible(2, stop_flag) {
                        send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                        return false;
                    }
                    continue;
                }

                if sleep_interruptible(wait_secs, stop_flag) {
                    send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                    return false;
                }

                let elapsed_after = match enrolled_dt {
                    Some(dt) => (Utc::now() - dt).num_seconds().max(0),
                    None => {
                        base_done
                            + i64::try_from(runner_start.elapsed().as_secs()).unwrap_or(i64::MAX)
                    }
                };
                let Some(step) = compute_video_step(
                    done,
                    needed,
                    elapsed_after,
                    clock_skew_penalty,
                    step_target,
                    retries_400 > 0,
                ) else {
                    continue;
                };
                let ts = (done + step).min(needed);
                let send_ts = (ts as f64 + subsec_jitter()).min(needed as f64);

                match client
                    .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                    .json(&json!({ "timestamp": send_ts }))
                    .send()
                {
                    Ok(r) if r.status().is_success() => {
                        retries_400 = 0;
                        if let Ok(v) = r.json::<Value>() {
                            completed = v["completed_at"].as_str().is_some();
                        }
                    }
                    Ok(r) if r.status().as_u16() == 429 => {
                        let detail = r.text().unwrap_or_default();
                        let wait = parse_retry_after_secs(&detail);
                        send_event(
                            tx,
                            notify,
                            BgEvent::Log(format!(
                                "{}: rate-limited (429), waiting {wait}s...",
                                quest.name
                            )),
                        );
                        if sleep_interruptible(wait, stop_flag) {
                            send_event(
                                tx,
                                notify,
                                BgEvent::Log(format!("Stopped {}.", quest.name)),
                            );
                            return false;
                        }
                        continue;
                    }
                    Ok(r) if r.status().as_u16() == 400 && retries_400 < 6 => {
                        retries_400 += 1;
                        clock_skew_penalty += 5;
                        let detail = r.text().unwrap_or_default();
                        if let Some(server_done) = fetch_server_progress(client, &quest.id) {
                            done = server_done;
                        }
                        send_event(
                            tx,
                            notify,
                            BgEvent::Log(format!(
                                "{}: Discord rejected timestamp ({detail}), syncing clock & retrying...",
                                quest.name
                            )),
                        );
                        if sleep_interruptible(3, stop_flag) {
                            send_event(
                                tx,
                                notify,
                                BgEvent::Log(format!("Stopped {}.", quest.name)),
                            );
                            return false;
                        }
                        continue;
                    }
                    Ok(r) => {
                        let status = r.status();
                        let detail = r.text().unwrap_or_default();
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Video progress HTTP {status}: {detail}")),
                        );
                        return false;
                    }
                    Err(e) => {
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Video progress error: {e}")),
                        );
                        return false;
                    }
                }

                done = ts;
                let is_done = done >= needed;
                send_event(
                    tx,
                    notify,
                    BgEvent::ProgressUpdated {
                        run_id,
                        quest_id: quest.id.clone(),
                        done,
                        completed: is_done,
                    },
                );
                send_event(
                    tx,
                    notify,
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
                                tx,
                                notify,
                                BgEvent::Error(format!("Final video ping failed: {e}")),
                            );
                        }
                    }
                    send_event(
                        tx,
                        notify,
                        BgEvent::Log(format!("Completed {}!", quest.name)),
                    );
                    return true;
                }
            }
            true
        }
        "PLAY_ON_DESKTOP" | "PLAY_ON_DESKTOP_V2" => {
            let task_key = quest.task.as_str();
            let Some(app_id) = quest
                .app_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                send_event(
                    tx,
                    notify,
                    BgEvent::Error(format!(
                        "{}: missing application_id for {task_key} quest.",
                        quest.name
                    )),
                );
                return false;
            };
            loop {
                if stop_flag.load(Ordering::Relaxed) {
                    send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                    return false;
                }
                match client
                    .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                    .json(&json!({ "application_id": app_id, "terminal": false }))
                    .send()
                {
                    Ok(r) if r.status().is_success() => {
                        if let Ok(v) = r.json::<Value>() {
                            if let Some(val) = json_i64(&v["progress"][task_key]["value"])
                                .or_else(|| json_i64(&v["progress"]["PLAY_ON_DESKTOP"]["value"]))
                                .or_else(|| json_i64(&v["stream_progress_seconds"]))
                            {
                                done = val;
                            }
                        }
                    }
                    Ok(r) if r.status().as_u16() == 429 => {
                        let detail = r.text().unwrap_or_default();
                        let wait = parse_retry_after_secs(&detail);
                        if sleep_interruptible(wait, stop_flag) {
                            send_event(
                                tx,
                                notify,
                                BgEvent::Log(format!("Stopped {}.", quest.name)),
                            );
                            return false;
                        }
                        continue;
                    }
                    Ok(r) => {
                        let status = r.status();
                        let detail = r.text().unwrap_or_default();
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Heartbeat HTTP {status}: {detail}")),
                        );
                        return false;
                    }
                    Err(e) => {
                        send_event(tx, notify, BgEvent::Error(format!("Heartbeat error: {e}")));
                        return false;
                    }
                }

                let is_done = done >= needed;
                send_event(
                    tx,
                    notify,
                    BgEvent::ProgressUpdated {
                        run_id,
                        quest_id: quest.id.clone(),
                        done,
                        completed: is_done,
                    },
                );
                send_event(
                    tx,
                    notify,
                    BgEvent::Log(format!("{}: {done}/{needed}s", quest.name)),
                );

                if is_done {
                    if let Err(e) = client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "application_id": app_id, "terminal": true }))
                        .send()
                    {
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Terminal heartbeat failed: {e}")),
                        );
                    }
                    send_event(
                        tx,
                        notify,
                        BgEvent::Log(format!("Completed {}!", quest.name)),
                    );
                    return true;
                }

                if sleep_interruptible(20, stop_flag) {
                    send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                    return false;
                }
            }
        }
        "PLAY_ACTIVITY" => {
            let Some(ch_id) = resolve_activity_channel_id(client) else {
                send_event(
                    tx,
                    notify,
                    BgEvent::Error(format!(
                        "{}: could not find any DM or server channel for PLAY_ACTIVITY stream key.",
                        quest.name
                    )),
                );
                return false;
            };
            let stream_key = format!("call:{ch_id}:1");
            loop {
                if stop_flag.load(Ordering::Relaxed) {
                    send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                    return false;
                }
                match client
                    .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                    .json(&json!({ "stream_key": stream_key, "terminal": false }))
                    .send()
                {
                    Ok(r) if r.status().is_success() => {
                        if let Ok(v) = r.json::<Value>() {
                            if let Some(val) = json_i64(&v["progress"]["PLAY_ACTIVITY"]["value"])
                                .or_else(|| json_i64(&v["stream_progress_seconds"]))
                            {
                                done = val;
                            }
                        }
                    }
                    Ok(r) if r.status().as_u16() == 429 => {
                        let detail = r.text().unwrap_or_default();
                        let wait = parse_retry_after_secs(&detail);
                        if sleep_interruptible(wait, stop_flag) {
                            send_event(
                                tx,
                                notify,
                                BgEvent::Log(format!("Stopped {}.", quest.name)),
                            );
                            return false;
                        }
                        continue;
                    }
                    Ok(r) => {
                        let status = r.status();
                        let detail = r.text().unwrap_or_default();
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Activity heartbeat HTTP {status}: {detail}")),
                        );
                        return false;
                    }
                    Err(e) => {
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Activity heartbeat error: {e}")),
                        );
                        return false;
                    }
                }

                let is_done = done >= needed;
                send_event(
                    tx,
                    notify,
                    BgEvent::ProgressUpdated {
                        run_id,
                        quest_id: quest.id.clone(),
                        done,
                        completed: is_done,
                    },
                );
                send_event(
                    tx,
                    notify,
                    BgEvent::Log(format!("{}: {done}/{needed}s", quest.name)),
                );

                if is_done {
                    if let Err(e) = client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "stream_key": stream_key, "terminal": true }))
                        .send()
                    {
                        send_event(
                            tx,
                            notify,
                            BgEvent::Error(format!("Terminal heartbeat failed: {e}")),
                        );
                    }
                    send_event(
                        tx,
                        notify,
                        BgEvent::Log(format!("Completed {}!", quest.name)),
                    );
                    return true;
                }

                if sleep_interruptible(20, stop_flag) {
                    send_event(tx, notify, BgEvent::Log(format!("Stopped {}.", quest.name)));
                    return false;
                }
            }
        }
        "STREAM_ON_DESKTOP" => {
            send_event(
                tx,
                notify,
                BgEvent::Error(
                    "STREAM_ON_DESKTOP requires streaming a window in VC with at least 1 other person."
                        .into(),
                ),
            );
            false
        }
        "ACHIEVEMENT_IN_ACTIVITY" => {
            send_event(
                tx,
                notify,
                BgEvent::Log(format!(
                    "{}: complete the achievement inside the Discord Activity (tracked by the activity server).",
                    quest.name
                )),
            );
            false
        }
        other => {
            send_event(
                tx,
                notify,
                BgEvent::Error(format!("Unsupported quest task: {other}")),
            );
            false
        }
    }
}

pub struct RunQueueJob {
    pub run_id: u64,
    pub token: String,
    pub net: NetworkConfig,
    pub quests: Vec<QuestItem>,
    pub video_speed: u32,
    pub stop_flag: Arc<AtomicBool>,
}

pub fn spawn_run_queue(job: RunQueueJob, tx: Sender<BgEvent>, notify: Arc<dyn Fn() + Send + Sync>) {
    thread::spawn(move || {
        let RunQueueJob {
            run_id,
            token,
            net,
            quests,
            video_speed,
            stop_flag,
        } = job;
        let client = match build_client(&token, &net) {
            Ok(c) => c,
            Err(e) => {
                send_event(&tx, notify.as_ref(), BgEvent::Error(e));
                send_event(&tx, notify.as_ref(), BgEvent::QuestFinished { run_id });
                return;
            }
        };

        let total = quests.len();
        if total > 1 {
            send_event(
                &tx,
                notify.as_ref(),
                BgEvent::Log(format!("Running queue of {total} accepted quests...")),
            );
        }

        for quest in &quests {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let ok = run_single_quest(
                run_id,
                &client,
                quest,
                video_speed,
                &stop_flag,
                &tx,
                notify.as_ref(),
            );
            if !ok && stop_flag.load(Ordering::Relaxed) {
                break;
            }
        }

        send_event(&tx, notify.as_ref(), BgEvent::QuestFinished { run_id });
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
                "claimed_at": null,
                "progress": { "WATCH_VIDEO": { "value": 15.75 } }
            }
        });

        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].task, "WATCH_VIDEO");
        assert!(items[0].is_video());
        assert_eq!(items[0].done, 15);
        assert_eq!(items[0].needed, 60);
        assert_eq!(items[0].status, QuestStatus::Accepted);
        assert!(!items[0].can_claim());
        assert_eq!(
            items[0].image_url.as_deref(),
            Some("https://cdn.discordapp.com/quests/12345/tile.png")
        );
        assert_eq!(items[0].reward_label.as_deref(), Some("200 Orbs"));
    }

    #[test]
    fn truncates_multibyte_raw_progress_without_panicking() {
        let multibyte = "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}".repeat(120);
        let q = json!({
            "id": "utf8-test",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": "UTF8 Quest" },
                "task_config_v2": { "tasks": { "WATCH_VIDEO": { "target": 30 } } }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00",
                "progress": { "note": multibyte, "WATCH_VIDEO": { "value": 5.9 } }
            }
        });
        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].done, 5);
        assert!(items[0]
            .raw_progress
            .as_deref()
            .is_some_and(|s| s.ends_with("...")));
    }

    #[test]
    fn marks_unclaimed_completed_quests_claimable() {
        let q = json!({
            "id": "999",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": "Done Quest" },
                "task_config_v2": { "tasks": { "WATCH_VIDEO": { "target": 60 } } }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00",
                "completed_at": "2026-12-02T00:00:00+00:00",
                "claimed_at": null
            }
        });

        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items[0].status, QuestStatus::Completed);
        assert!(items[0].can_claim());
    }

    #[test]
    fn console_only_quest_is_not_marked_runnable() {
        let q = json!({
            "id": "xbox-1",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "messages": { "quest_name": "Xbox Quest" },
                "task_config_v2": { "tasks": { "PLAY_ON_XBOX": { "target": 900 } } }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00"
            }
        });
        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items[0].kind(), QuestKind::Game);
        assert!(items[0].is_console_only());
        assert!(!items[0].is_runnable());
        assert_eq!(items[0].non_runnable_hint(), "Complete on Console");
    }

    #[test]
    fn prefers_play_on_desktop_v2_over_console_tasks() {
        let q = json!({
            "id": "multi-1",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "application": { "id": "123456789" },
                "messages": { "quest_name": "Multiplatform Quest" },
                "task_config_v2": {
                    "tasks": {
                        "PLAY_ON_PLAYSTATION": { "target": 900 },
                        "PLAY_ON_XBOX": { "target": 900 },
                        "PLAY_ON_DESKTOP_V2": { "target": 900 }
                    }
                }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00"
            }
        });
        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items[0].task, "PLAY_ON_DESKTOP_V2");
        assert!(items[0].is_runnable());
        assert!(!items[0].is_console_only());
    }

    #[test]
    fn checks_task_config_v1_when_v2_only_has_console_tasks() {
        let q = json!({
            "id": "v1-fallback-1",
            "config": {
                "expires_at": "2099-01-01T00:00:00+00:00",
                "application": { "id": "987654321" },
                "messages": { "quest_name": "Legacy Config Quest" },
                "task_config": {
                    "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } }
                },
                "task_config_v2": {
                    "tasks": { "PLAY_ON_PLAYSTATION": { "target": 900 } }
                }
            },
            "user_status": {
                "enrolled_at": "2026-12-01T00:00:00+00:00"
            }
        });
        let items = parse_and_merge_quests(vec![q], vec![]);
        assert_eq!(items[0].task, "PLAY_ON_DESKTOP");
        assert!(items[0].is_runnable());
        assert!(!items[0].is_console_only());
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
    fn validates_token_and_proxy_configuration() {
        let net = NetworkConfig::default();
        assert!(build_client("", &net).is_err());
        assert!(build_client("bad\ntoken", &net).is_err());

        let valid_proxy = NetworkConfig {
            proxy_url: "http://127.0.0.1:8080".to_string(),
            locale: "ja".to_string(),
        };
        assert!(build_client("abc.def.ghi", &valid_proxy).is_ok());

        let bad_proxy = NetworkConfig {
            proxy_url: "not a valid proxy url".to_string(),
            locale: "en-US".to_string(),
        };
        assert!(build_client("abc.def.ghi", &bad_proxy).is_err());
    }

    #[test]
    fn compute_video_step_respects_server_drift_cap_and_skew() {
        assert_eq!(compute_video_step(10, 60, 2, 0, 7, false), None);
        assert_eq!(compute_video_step(8, 60, 4, 0, 7, false), Some(4));
        assert_eq!(compute_video_step(8, 60, 10, 5, 7, true), Some(2));
        assert_eq!(compute_video_step(8, 60, 5, 5, 7, true), None);
    }

    #[test]
    fn disambiguates_multiple_accounts_per_client() {
        let t1 = format!("{}.a.b", B64.encode("110334260415161111"));
        let t2 = format!("{}.c.d", B64.encode("110334260415162222"));
        let res = disambiguate_detected_tokens(vec![
            DetectedToken {
                label: "Discord".into(),
                token: t1,
            },
            DetectedToken {
                label: "Discord".into(),
                token: t2,
            },
        ]);
        assert_eq!(res[0].label, "Discord (..1111)");
        assert_eq!(res[1].label, "Discord (..2222)");
    }

    #[test]
    fn filters_hides_expired_and_counts_tabs_consistently() {
        let quests = vec![
            QuestItem {
                id: "1".into(),
                name: "Zeta Game".into(),
                status: QuestStatus::Completed,
                claimed: true,
                is_new: false,
                task: "PLAY_ON_DESKTOP".into(),
                done: 900,
                needed: 900,
                app_id: Some("10".into()),
                image_url: None,
                reward_label: None,
                game_title: None,
                publisher: None,
                expires_at: None,
                enrolled_at: None,
                banner_url: None,
                raw_progress: None,
            },
            QuestItem {
                id: "2".into(),
                name: "Alpha Video".into(),
                status: QuestStatus::Accepted,
                claimed: false,
                is_new: false,
                task: "WATCH_VIDEO".into(),
                done: 20,
                needed: 60,
                app_id: None,
                image_url: None,
                reward_label: None,
                game_title: None,
                publisher: None,
                expires_at: None,
                enrolled_at: None,
                banner_url: None,
                raw_progress: None,
            },
            QuestItem {
                id: "3".into(),
                name: "Old Expired".into(),
                status: QuestStatus::Expired,
                claimed: false,
                is_new: false,
                task: "WATCH_VIDEO".into(),
                done: 0,
                needed: 60,
                app_id: None,
                image_url: None,
                reward_label: None,
                game_title: None,
                publisher: None,
                expires_at: None,
                enrolled_at: None,
                banner_url: None,
                raw_progress: None,
            },
        ];

        let counts_hidden = compute_tab_counts(&quests, true);
        assert_eq!(counts_hidden.all, 2);
        assert_eq!(counts_hidden.video, 1);
        assert_eq!(counts_hidden.runnable, 1);

        let counts_shown = compute_tab_counts(&quests, false);
        assert_eq!(counts_shown.all, 3);
        assert_eq!(counts_shown.video, 2);

        let without_expired = filter_and_sort_indices(
            &quests,
            Tab::All,
            TypeFilter::All,
            SortMode::ActiveFirst,
            true,
            "",
        );
        assert_eq!(without_expired, vec![1, 0]);

        let with_expired = filter_and_sort_indices(
            &quests,
            Tab::All,
            TypeFilter::All,
            SortMode::ActiveFirst,
            false,
            "",
        );
        assert_eq!(with_expired, vec![1, 0, 2]);
    }

    #[test]
    fn formats_end_date_and_rejects_garbage() {
        let label = format_end_date("2026-12-28T12:00:00+00:00");
        assert_eq!(label.as_deref().map(str::len), Some(5));
        assert_eq!(format_end_date("not a date"), None);
    }
}
