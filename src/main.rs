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
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://discord.com/api/v9";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9000 Chrome/120.0.0.0 Electron/28.0.0 Safari/537.36";
const SUPPORTED_TASKS: &[&str] = &[
    "WATCH_VIDEO",
    "PLAY_ON_DESKTOP",
    "STREAM_ON_DESKTOP",
    "PLAY_ACTIVITY",
    "WATCH_VIDEO_ON_MOBILE",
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
    running: bool,
    raw_images: HashMap<String, egui::ColorImage>,
}

struct QuestApp {
    token: String,
    show_token: bool,
    tab: Tab,
    state: Arc<Mutex<AppState>>,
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
            running: false,
            raw_images: HashMap::new(),
        }));

        if !token.is_empty() {
            load_quests_bg(token.clone(), state.clone());
        }

        Self {
            token,
            show_token: false,
            tab: Tab::All,
            state,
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
            .or_else(|| q["config"].get("task_config"));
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
            }
        }

        let image_url = q["config"]["assets"]["game_tile"]
            .as_str()
            .or_else(|| q["config"]["assets"]["hero"].as_str())
            .or_else(|| q["config"]["assets"]["logotype"].as_str())
            .map(|asset| {
                if asset.starts_with("http") {
                    asset.to_string()
                } else {
                    format!("https://cdn.discordapp.com/quests/{id}/{asset}")
                }
            });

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

                    for (qid, url) in img_jobs {
                        if let Ok(img_resp) = client.get(&url).send() {
                            if let Ok(bytes) = img_resp.bytes() {
                                if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                                    let rgba = dyn_img.to_rgba8();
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
            Ok(r) => push_log(&state, format!("HTTP {}: failed to load quests.", r.status())),
            Err(e) => push_log(&state, format!("Request error: {e}")),
        }
    });
}

fn run_quest_bg(token: String, quest: QuestItem, state: Arc<Mutex<AppState>>) {
    thread::spawn(move || {
        if let Ok(mut s) = state.lock() {
            s.running = true;
        }
        let client = match build_client(&token) {
            Ok(c) => c,
            Err(e) => {
                push_log(&state, format!("Error: {e}"));
                if let Ok(mut s) = state.lock() {
                    s.running = false;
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
                    let remaining = (needed - done).min(wait_secs);
                    thread::sleep(Duration::from_secs(remaining.max(1) as u64));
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
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if ts >= needed {
                        break;
                    }
                }
                if !completed {
                    let _ = client
                        .post(format!("{API_BASE}/quests/{}/video-progress", quest.id))
                        .json(&json!({ "timestamp": needed }))
                        .send();
                }
                push_log(&state, format!("Completed {}!", quest.name));
            }
            "PLAY_ON_DESKTOP" => {
                let app_id = quest.app_id.clone().unwrap_or_default();
                loop {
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
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if done >= needed {
                        let _ = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "application_id": app_id, "terminal": true }))
                            .send();
                        break;
                    }
                    thread::sleep(Duration::from_secs(20));
                }
                push_log(&state, format!("Completed {}!", quest.name));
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
                        }
                    }
                    push_log(&state, format!("{}: {done}/{needed}s", quest.name));
                    if done >= needed {
                        let _ = client
                            .post(format!("{API_BASE}/quests/{}/heartbeat", quest.id))
                            .json(&json!({ "stream_key": stream_key, "terminal": true }))
                            .send();
                        break;
                    }
                    thread::sleep(Duration::from_secs(20));
                }
                push_log(&state, format!("Completed {}!", quest.name));
            }
            "STREAM_ON_DESKTOP" => {
                push_log(&state, "STREAM_ON_DESKTOP requires streaming a window in VC with 1+ person.".into());
            }
            _ => push_log(&state, format!("Unsupported task: {}", quest.task)),
        }

        if let Ok(mut s) = state.lock() {
            s.running = false;
        }
    });
}

impl eframe::App for QuestApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(400));

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(30, 31, 34);
        visuals.window_fill = Color32::from_rgb(30, 31, 34);
        visuals.extreme_bg_color = Color32::from_rgb(24, 25, 28);
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(43, 45, 49);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(56, 58, 64);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(71, 82, 196);
        visuals.selection.bg_fill = Color32::from_rgb(88, 101, 242);
        ctx.set_visuals(visuals);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(RichText::new("Discord Quest Manager").color(Color32::WHITE).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let running = self.state.lock().map(|s| s.running).unwrap_or(false);
                    let (label, color) = if running {
                        ("Running", Color32::from_rgb(35, 165, 90))
                    } else {
                        ("Idle", Color32::from_rgb(128, 132, 142))
                    };
                    ui.label(RichText::new(label).color(color).small().strong());
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, color);
                });
            });
            ui.add_space(8.0);

            egui::Frame::none()
                .fill(Color32::from_rgb(43, 45, 49))
                .rounding(Rounding::same(8.0))
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Token").color(Color32::LIGHT_GRAY));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.token)
                                .password(!self.show_token)
                                .desired_width(250.0)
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
            let (quests, logs, running, new_images) = {
                let mut s = self.state.lock().unwrap();
                let imgs: Vec<(String, egui::ColorImage)> = s.raw_images.drain().collect();
                (s.quests.clone(), s.logs.clone(), s.running, imgs)
            };
            for (qid, color_img) in new_images {
                let tex = ctx.load_texture(format!("quest_{qid}"), color_img, egui::TextureOptions::LINEAR);
                self.textures.insert(qid, tex);
            }

            let all_count = quests.len();
            let acc_count = quests.iter().filter(|q| q.enrolled && !q.completed && !q.expired).count();
            let vid_count = quests.iter().filter(|q| q.task == "WATCH_VIDEO" || q.task == "WATCH_VIDEO_ON_MOBILE").count();
            let comp_count = quests.iter().filter(|q| q.completed).count();

            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::All, format!("All ({all_count})"));
                ui.selectable_value(&mut self.tab, Tab::Accepted, format!("Accepted ({acc_count})"));
                ui.selectable_value(&mut self.tab, Tab::Video, format!("Video ({vid_count})"));
                ui.selectable_value(&mut self.tab, Tab::Completed, format!("Completed ({comp_count})"));
            });
            ui.separator();

            let list_height = (ui.available_height() - 145.0).max(160.0);
            egui::ScrollArea::vertical().max_height(list_height).show(ui, |ui| {
                for q in quests {
                    let show = match self.tab {
                        Tab::All => true,
                        Tab::Accepted => q.enrolled && !q.completed && !q.expired,
                        Tab::Video => q.task == "WATCH_VIDEO" || q.task == "WATCH_VIDEO_ON_MOBILE",
                        Tab::Completed => q.completed,
                    };
                    if !show {
                        continue;
                    }

                    let badge_color = match q.status.as_str() {
                        "Accepted" => Color32::from_rgb(88, 101, 242),
                        "Completed" => Color32::from_rgb(35, 165, 90),
                        "Expired" => Color32::from_rgb(218, 55, 60),
                        _ => Color32::from_rgb(100, 104, 114),
                    };

                    egui::Frame::none()
                        .fill(Color32::from_rgb(43, 45, 49))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(56, 58, 64)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if let Some(tex) = self.textures.get(&q.id) {
                                    ui.add(egui::Image::new(tex).fit_to_exact_size(Vec2::new(48.0, 48.0)).rounding(Rounding::same(6.0)));
                                }
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&q.name).color(Color32::WHITE).strong());
                                        ui.label(RichText::new(format!(" {} ", q.status)).background_color(badge_color).color(Color32::WHITE).small());
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(RichText::new(&q.task).color(Color32::GRAY).small());
                                        });
                                    });
                                    ui.add_space(4.0);
                                    if q.needed > 0 {
                                        let frac = (q.done as f32 / q.needed as f32).clamp(0.0, 1.0);
                                        ui.add(
                                            egui::ProgressBar::new(frac)
                                                .fill(Color32::from_rgb(88, 101, 242))
                                                .text(format!("{}/{}s", q.done, q.needed)),
                                        );
                                    }
                                    if q.enrolled && !q.completed && !q.expired {
                                        ui.add_space(4.0);
                                        let btn = egui::Button::new(RichText::new("Run Quest").color(Color32::WHITE))
                                            .fill(Color32::from_rgb(35, 165, 90))
                                            .min_size(Vec2::new(90.0, 24.0));
                                        if ui.add_enabled(!running, btn).clicked() {
                                            run_quest_bg(self.token.clone(), q.clone(), self.state.clone());
                                        }
                                    }
                                });
                            });
                        });
                    ui.add_space(6.0);
                }
            });

            ui.separator();
            ui.label(RichText::new("Activity Log").color(Color32::LIGHT_GRAY).small());
            egui::Frame::none()
                .fill(Color32::from_rgb(24, 25, 28))
                .rounding(Rounding::same(6.0))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(95.0).stick_to_bottom(true).show(ui, |ui| {
                        for line in logs {
                            ui.label(RichText::new(line).monospace().small().color(Color32::from_rgb(181, 186, 193)));
                        }
                    });
                });
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([640.0, 600.0])
            .with_min_inner_size([520.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Discord Quest Manager",
        options,
        Box::new(|_cc| Ok(Box::new(QuestApp::new()))),
    )
}
