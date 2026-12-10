// discord-quest/src/main.rs
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::{DateTime, Utc};
use eframe::egui::{self, Color32, RichText, Rounding, Stroke, Vec2};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://discord.com/api/v9";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9000 Chrome/120.0.0.0 Electron/28.0.0 Safari/537.36";
const SUPPORTED_TASKS: &[&str] = &[
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "PLAY_ON_DESKTOP",
    "STREAM_ON_DESKTOP",
    "PLAY_ACTIVITY",
];

#[derive(Clone, PartialEq)]
enum Tab {
    All,
    Accepted,
    Video,
    Completed,
}

#[derive(Clone)]
struct QuestItem {
    id: String,
    name: String,
    status: String,
    enrolled: bool,
    completed: bool,
    expired: bool,
    task: String,
    done: i64,
    needed: i64,
    app_id: Option<String>,
    image_url: Option<String>,
}

struct AppState {
    quests: Vec<QuestItem>,
    logs: Vec<String>,
    running_quest_id: Option<String>,
    raw_images: HashMap<String, egui::ColorImage>,
}

struct QuestApp {
    token: String,
    show_token: bool,
    tab: Tab,
    search: String,
    state: Arc<Mutex<AppState>>,
    stop_flag: Arc<AtomicBool>,
    textures: HashMap<String, egui::TextureHandle>,
}

#[cfg(windows)]
fn dpapi_decrypt(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    unsafe {
        let mut in_blob = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        if CryptUnprotectData(
            &mut in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut out_blob,
        ) != 0
        {
            let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
            let res = slice.to_vec();
            windows_sys::Win32::Foundation::LocalFree(out_blob.pbData as _);
            Some(res)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn dpapi_decrypt(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

fn detect_discord_token() -> Option<String> {
    let appdata = env::var("APPDATA").ok()?;
    let variants = ["discord", "discordcanary", "discordptb", "discorddevelopment"];

    for dir_name in variants {
        let base = PathBuf::from(&appdata).join(dir_name);
        let local_state_path = base.join("Local State");
        let leveldb_dir = base.join("Local Storage").join("leveldb");
        if !local_state_path.exists() || !leveldb_dir.exists() {
            continue;
        }

        let state_str = fs::read_to_string(&local_state_path).ok()?;
        let state_json: Value = serde_json::from_str(&state_str).ok()?;
        let enc_key_b64 = state_json["os_crypt"]["encrypted_key"].as_str()?;
        let enc_key = B64.decode(enc_key_b64).ok()?;
        if enc_key.len() <= 5 {
            continue;
        }
        let master_key = dpapi_decrypt(&enc_key[5..])?;
        let cipher = Aes256Gcm::new_from_slice(&master_key).ok()?;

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
                            .find(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '/' && c != '=')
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

impl QuestApp {
    fn new() -> Self {
        let mut initial_logs = Vec::new();
        let token = env::var("DISCORD_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let detected = detect_discord_token();
                if detected.is_some() {
                    initial_logs.push("Auto-detected Discord token from local client.".into());
                }
                detected
            })
            .unwrap_or_default();

        if token.is_empty() {
            initial_logs.push("Enter your Discord token or click Auto-Detect, then Load Quests.".into());
        }

        let state = Arc::new(Mutex::new(AppState {
            quests: Vec::new(),
            logs: initial_logs,
            running_quest_id: None,
            raw_images: HashMap::new(),
        }));

        if !token.is_empty() {
            load_quests_bg(token.clone(), state.clone());
        }

        Self {
            token,
            show_token: false,
            tab: Tab::All,
            search: String::new(),
            state,
            stop_flag: Arc::new(AtomicBool::new(false)),
            textures: HashMap::new(),
        }
    }
}

fn build_client(token: &str) -> Result<Client, String> {
    let mut headers = HeaderMap::new();
    let auth = HeaderValue::from_str(token.trim()).map_err(|_| "Invalid token format".to_string())?;
    headers.insert(AUTHORIZATION, auth);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(USER_AGENT, HeaderValue::from_static(UA));
    Client::builder()
        .default_headers(headers)
        .build()
        .map_err(|e| format!("Client error: {e}"))
}

fn is_expired(quest: &Value) -> bool {
    if let Some(exp) = quest["config"]["expires_at"].as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(exp) {
            return dt.with_timezone(&Utc) <= Utc::now();
        }
    }
    false
}

fn pick_quest_image(id: &str, assets: &Value) -> Option<String> {
    let keys = ["game_tile_dark", "game_tile_light", "game_tile", "hero", "quest_bar_hero"];
    for key in keys {
        if let Some(val) = assets[key].as_str() {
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

fn parse_quests(raw: Vec<Value>) -> Vec<QuestItem> {
    let mut out = Vec::new();
    for q in raw {
        let id = q["id"].as_str().unwrap_or_default().to_string();
        let name = q["config"]["messages"]["quest_name"]
            .as_str()
            .unwrap_or("Unknown")
            .to_string();
        let enrolled = q["user_status"]["enrolled_at"].as_str().is_some();
        let completed = q["user_status"]["completed_at"].as_str().is_some();
        let expired = is_expired(&q);

        let status = if completed {
            "Completed"
        } else if expired {
            "Expired"
        } else if enrolled {
            "Accepted"
        } else {
            "Available"
        }
        .to_string();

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
                        done = q["user_status"]["progress"][t]["value"].as_i64().unwrap_or(0);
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
                        done = q["user_status"]["progress"][k]["value"].as_i64().unwrap_or(0);
                    }
                }
            }
        }

        let image_url = pick_quest_image(&id, &q["config"]["assets"]);

        out.push(QuestItem {
            id,
            name,
            status,
            enrolled,
            completed,
            expired,
            task: task_name,
            done,
            needed,
            app_id,
            image_url,
        });
    }
    out
}

fn push_log(state: &Arc<Mutex<AppState>>, msg: String) {
    if let Ok(mut s) = state.lock() {
        s.logs.push(msg);
        if s.logs.len() > 200 {
            s.logs.remove(0);
        }
    }
}

fn load_quests_bg(token: String, state: Arc<Mutex<AppState>>) {
    thread::spawn(move || {
        push_log(&state, "Fetching quests...".into());
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                push_log(&state, format!("Error: {e}"));
                return;
            }
        };
        let resp = client.get(format!("{API_BASE}/quests/@me")).send();
        match resp {
            Ok(r) if r.status().is_success() => {
                if let Ok(body) = r.json::<Value>() {
                    let raw = body["quests"].as_array().cloned().unwrap_or_default();
                    let parsed = parse_quests(raw);
                    let count = parsed.len();
                    let img_jobs: Vec<(String, String)> = parsed
                        .iter()
                        .filter_map(|q| q.image_url.as_ref().map(|u| (q.id.clone(), u.clone())))
                        .collect();
                    if let Ok(mut s) = state.lock() {
                        s.quests = parsed;
                    }
                    push_log(&state, format!("Loaded {count} quests."));

                    let cdn_client = Client::builder()
                        .timeout(Duration::from_secs(10))
                        .build()
                        .unwrap_or_else(|_| Client::new());

                    for (qid, url) in img_jobs {
                        if let Ok(img_resp) = cdn_client.get(&url).send() {
                            if img_resp.status().is_success() {
                                if let Ok(bytes) = img_resp.bytes() {
                                    if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                                        let thumb = dyn_img.thumbnail(96, 96);
                                        let rgba = thumb.to_rgba8();
                                        let size = [rgba.width() as usize, rgba.height() as usize];
                                        let color_img = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                                        if let Ok(mut s) = state.lock() {
                                            s.raw_images.insert(qid, color_img);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(r) => push_log(&state, format!("HTTP {}: failed to load quests.", r.status())),
            Err(e) => push_log(&state, format!("Request error: {e}")),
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

fn run_quest_bg(
    token: String,
    quest: QuestItem,
    state: Arc<Mutex<AppState>>,
    stop_flag: Arc<AtomicBool>,
) {
    stop_flag.store(false, Ordering::Relaxed);
    thread::spawn(move || {
        if let Ok(mut s) = state.lock() {
            s.running_quest_id = Some(quest.id.clone());
        }
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                push_log(&state, format!("Error: {e}"));
                if let Ok(mut s) = state.lock() {
                    s.running_quest_id = None;
                }
                return;
            }
        };

        let mut done = quest.done;
        let needed = quest.needed;
        push_log(&state, format!("Starting {} ({})...", quest.name, quest.task));

        match quest.task.as_str() {
            "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => {
                let speed = 15;
                let wait_secs = 4;
                let mut completed = false;
                loop {
                    if sleep_interruptible(wait_secs, &stop_flag) {
                        push_log(&state, format!("Stopped {}.", quest.name));
                        break;
                    }
                    let ts = done + speed;
                    let jitter = (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos() % 1000) as f64 / 1000.0;
                    let send_ts = (ts as f64 + jitter).min(needed as f64);
                    if let Ok(r) = client
                        .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                        .json(&json!({ "timestamp": send_ts }))
                        .send()
                    {
                        if let Ok(v) = r.json::<Value>() {
                            completed = v["completed_at"].as_str().is_some();
                        }
                    }
                    done = ts.min(needed);
                    if let Ok(mut s) = state.lock() {
                        if let Some(q) = s.quests.iter_mut().find(|x| x.id == quest.id) {
                            q.done = done;
                            if done >= needed {
                                q.completed = true;
                                q.status = "Completed".into();
                            }
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if ts >= needed {
                        if !completed {
                            let _ = client
                                .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                                .json(&json!({ "timestamp": needed }))
                                .send();
                        }
                        push_log(&state, format!("Completed {}!", quest.name));
                        break;
                    }
                }
            }
            "PLAY_ON_DESKTOP" => {
                let app_id = quest.app_id.clone().unwrap_or_default();
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        push_log(&state, format!("Stopped {}.", quest.name));
                        break;
                    }
                    if let Ok(r) = client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "application_id": app_id, "terminal": false }))
                        .send()
                    {
                        if let Ok(v) = r.json::<Value>() {
                            if let Some(val) = v["progress"]["PLAY_ON_DESKTOP"]["value"].as_i64() {
                                done = val;
                            }
                        }
                    }
                    if let Ok(mut s) = state.lock() {
                        if let Some(q) = s.quests.iter_mut().find(|x| x.id == quest.id) {
                            q.done = done;
                            if done >= needed {
                                q.completed = true;
                                q.status = "Completed".into();
                            }
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if done >= needed {
                        let _ = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "application_id": app_id, "terminal": true }))
                            .send();
                        push_log(&state, format!("Completed {}!", quest.name));
                        break;
                    }
                    if sleep_interruptible(20, &stop_flag) {
                        push_log(&state, format!("Stopped {}.", quest.name));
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
                        push_log(&state, format!("Stopped {}.", quest.name));
                        break;
                    }
                    if let Ok(r) = client
                        .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                        .json(&json!({ "stream_key": stream_key, "terminal": false }))
                        .send()
                    {
                        if let Ok(v) = r.json::<Value>() {
                            if let Some(val) = v["progress"]["PLAY_ACTIVITY"]["value"].as_i64() {
                                done = val;
                            }
                        }
                    }
                    if let Ok(mut s) = state.lock() {
                        if let Some(q) = s.quests.iter_mut().find(|x| x.id == quest.id) {
                            q.done = done;
                            if done >= needed {
                                q.completed = true;
                                q.status = "Completed".into();
                            }
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if done >= needed {
                        let _ = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "stream_key": stream_key, "terminal": true }))
                            .send();
                        push_log(&state, format!("Completed {}!", quest.name));
                        break;
                    }
                    if sleep_interruptible(20, &stop_flag) {
                        push_log(&state, format!("Stopped {}.", quest.name));
                        break;
                    }
                }
            }
            "STREAM_ON_DESKTOP" => {
                push_log(&state, "STREAM_ON_DESKTOP requires streaming a window in VC with 1+ person.".into());
            }
            _ => push_log(&state, format!("Unsupported task: {}", quest.task)),
        }

        if let Ok(mut s) = state.lock() {
            s.running_quest_id = None;
        }
    });
}

fn is_video_task(task: &str) -> bool {
    task.starts_with("WATCH_VIDEO")
}

impl eframe::App for QuestApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(300));

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(24, 25, 29);
        visuals.window_fill = Color32::from_rgb(24, 25, 29);
        visuals.extreme_bg_color = Color32::from_rgb(17, 18, 21);
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(35, 37, 42);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(48, 51, 58);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(71, 82, 196);
        visuals.selection.bg_fill = Color32::from_rgb(88, 101, 242);
        ctx.set_visuals(visuals);

        let (quests, logs, running_id, new_images) = {
            let mut s = self.state.lock().unwrap();
            let imgs: Vec<(String, egui::ColorImage)> = s.raw_images.drain().collect();
            (s.quests.clone(), s.logs.clone(), s.running_quest_id.clone(), imgs)
        };
        for (qid, color_img) in new_images {
            let tex = ctx.load_texture(format!("quest_{qid}"), color_img, egui::TextureOptions::LINEAR);
            self.textures.insert(qid, tex);
        }
        let any_running = running_id.is_some();

        egui::TopBottomPanel::top("header_panel")
            .frame(egui::Frame::none().fill(Color32::from_rgb(24, 25, 29)).inner_margin(egui::Margin::symmetric(14.0, 10.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(RichText::new("Discord Quest Manager").size(20.0).color(Color32::WHITE).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (label, color) = if any_running {
                            ("Running", Color32::from_rgb(35, 165, 90))
                        } else {
                            ("Idle", Color32::from_rgb(138, 142, 152))
                        };
                        ui.label(RichText::new(label).color(color).strong().small());
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.5, color);
                    });
                });

                ui.add_space(8.0);
                egui::Frame::none()
                    .fill(Color32::from_rgb(35, 37, 42))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(48, 51, 58)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Token").color(Color32::from_rgb(181, 186, 193)));
                            let edit_w = (ui.available_width() - 255.0).max(120.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.token)
                                    .password(!self.show_token)
                                    .desired_width(edit_w)
                                    .hint_text("Discord token..."),
                            );
                            if ui.button(if self.show_token { "Hide" } else { "Show" }).clicked() {
                                self.show_token = !self.show_token;
                            }
                            if ui.button("Auto-Detect").clicked() {
                                if let Some(tok) = detect_discord_token() {
                                    self.token = tok;
                                    push_log(&self.state, "Auto-detected Discord token.".into());
                                } else {
                                    push_log(&self.state, "Could not auto-detect token from local Discord app.".into());
                                }
                            }
                            let load_btn = egui::Button::new(RichText::new("Load Quests").color(Color32::WHITE))
                                .fill(Color32::from_rgb(88, 101, 242));
                            if ui.add(load_btn).clicked() {
                                load_quests_bg(self.token.clone(), self.state.clone());
                            }
                        });
                    });

                ui.add_space(8.0);
                let all_count = quests.len();
                let acc_count = quests.iter().filter(|q| q.enrolled && !q.completed && !q.expired).count();
                let vid_count = quests.iter().filter(|q| is_video_task(&q.task)).count();
                let comp_count = quests.iter().filter(|q| q.completed).count();

                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::All, format!("All ({all_count})"));
                    ui.selectable_value(&mut self.tab, Tab::Accepted, format!("Accepted ({acc_count})"));
                    ui.selectable_value(&mut self.tab, Tab::Video, format!("Video ({vid_count})"));
                    ui.selectable_value(&mut self.tab, Tab::Completed, format!("Completed ({comp_count})"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search)
                                .desired_width(140.0)
                                .hint_text("Search quests..."),
                        );
                    });
                });
            });

        egui::TopBottomPanel::bottom("log_panel")
            .frame(egui::Frame::none().fill(Color32::from_rgb(24, 25, 29)).inner_margin(egui::Margin::symmetric(14.0, 10.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Activity Log").color(Color32::from_rgb(181, 186, 193)).small().strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Clear").clicked() {
                            if let Ok(mut s) = self.state.lock() {
                                s.logs.clear();
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                egui::Frame::none()
                    .fill(Color32::from_rgb(17, 18, 21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(42, 44, 50)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .max_height(85.0)
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                for line in &logs {
                                    ui.label(RichText::new(line).monospace().small().color(Color32::from_rgb(181, 186, 193)));
                                }
                            });
                    });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::from_rgb(24, 25, 29)).inner_margin(egui::Margin::symmetric(14.0, 4.0)))
            .show(ctx, |ui| {
                let query = self.search.trim().to_lowercase();
                let mut shown = 0;

                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    for q in &quests {
                        let tab_match = match self.tab {
                            Tab::All => true,
                            Tab::Accepted => q.enrolled && !q.completed && !q.expired,
                            Tab::Video => is_video_task(&q.task),
                            Tab::Completed => q.completed,
                        };
                        let search_match = query.is_empty() || q.name.to_lowercase().contains(&query);
                        if !tab_match || !search_match {
                            continue;
                        }
                        shown += 1;

                        let is_this_running = running_id.as_deref() == Some(q.id.as_str());
                        let badge_color = match q.status.as_str() {
                            "Accepted" => Color32::from_rgb(88, 101, 242),
                            "Completed" => Color32::from_rgb(35, 165, 90),
                            "Expired" => Color32::from_rgb(218, 55, 60),
                            _ => Color32::from_rgb(86, 90, 99),
                        };
                        let bar_color = if q.completed {
                            Color32::from_rgb(35, 165, 90)
                        } else {
                            Color32::from_rgb(88, 101, 242)
                        };

                        egui::Frame::none()
                            .fill(Color32::from_rgb(35, 37, 42))
                            .stroke(Stroke::new(
                                1.0,
                                if is_this_running {
                                    Color32::from_rgb(35, 165, 90)
                                } else {
                                    Color32::from_rgb(50, 53, 60)
                                },
                            ))
                            .rounding(Rounding::same(10.0))
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(tex) = self.textures.get(&q.id) {
                                        ui.add(
                                            egui::Image::new(tex)
                                                .fit_to_exact_size(Vec2::new(52.0, 52.0))
                                                .rounding(Rounding::same(8.0)),
                                        );
                                    } else {
                                        let (rect, _) = ui.allocate_exact_size(Vec2::new(52.0, 52.0), egui::Sense::hover());
                                        ui.painter().rect_filled(rect, Rounding::same(8.0), Color32::from_rgb(48, 51, 58));
                                        let initial = q.name.chars().next().unwrap_or('Q').to_string();
                                        ui.painter().text(
                                            rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            initial,
                                            egui::FontId::proportional(20.0),
                                            Color32::from_rgb(181, 186, 193),
                                        );
                                    }

                                    ui.add_space(6.0);
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(&q.name).size(15.0).color(Color32::WHITE).strong());
                                            ui.label(
                                                RichText::new(format!(" {} ", q.status))
                                                    .background_color(badge_color)
                                                    .color(Color32::WHITE)
                                                    .small(),
                                            );
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.label(RichText::new(&q.task).color(Color32::from_rgb(148, 155, 164)).small());
                                            });
                                        });

                                        ui.add_space(6.0);
                                        if q.needed > 0 {
                                            let frac = (q.done as f32 / q.needed as f32).clamp(0.0, 1.0);
                                            let pct = (frac * 100.0) as i32;
                                            ui.add(
                                                egui::ProgressBar::new(frac)
                                                    .fill(bar_color)
                                                    .desired_height(18.0)
                                                    .text(format!("{}/{}s ({pct}%)", q.done, q.needed)),
                                            );
                                        }

                                        if q.enrolled && !q.completed && !q.expired {
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                if is_this_running {
                                                    let stop_btn = egui::Button::new(RichText::new("Stop Quest").color(Color32::WHITE))
                                                        .fill(Color32::from_rgb(218, 55, 60))
                                                        .min_size(Vec2::new(100.0, 26.0));
                                                    if ui.add(stop_btn).clicked() {
                                                        self.stop_flag.store(true, Ordering::Relaxed);
                                                    }
                                                } else {
                                                    let run_btn = egui::Button::new(RichText::new("Run Quest").color(Color32::WHITE))
                                                        .fill(Color32::from_rgb(35, 165, 90))
                                                        .min_size(Vec2::new(100.0, 26.0));
                                                    if ui.add_enabled(!any_running, run_btn).clicked() {
                                                        run_quest_bg(
                                                            self.token.clone(),
                                                            q.clone(),
                                                            self.state.clone(),
                                                            self.stop_flag.clone(),
                                                        );
                                                    }
                                                }
                                            });
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    if shown == 0 {
                        ui.add_space(30.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("No quests in this category.").color(Color32::GRAY).size(14.0));
                        });
                    }
                });
            });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([680.0, 640.0])
            .with_min_inner_size([560.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Discord Quest Manager",
        options,
        Box::new(|_cc| Ok(Box::new(QuestApp::new()))),
    )
}
