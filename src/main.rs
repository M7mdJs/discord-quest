// discord-quest-cli/src/main.rs
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::{DateTime, Utc};
use eframe::egui;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};
use std::env;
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
}

struct AppState {
    quests: Vec<QuestItem>,
    logs: Vec<String>,
    running: bool,
}

struct QuestApp {
    token: String,
    only_accepted: bool,
    state: Arc<Mutex<AppState>>,
}

impl QuestApp {
    fn new() -> Self {
        let token = env::var("DISCORD_TOKEN").unwrap_or_default();
        Self {
            token,
            only_accepted: false,
            state: Arc::new(Mutex::new(AppState {
                quests: Vec::new(),
                logs: vec!["Enter your Discord token and click Load Quests.".into()],
                running: false,
            })),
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
                    if let Ok(mut s) = state.lock() {
                        s.quests = parsed;
                    }
                    push_log(&state, format!("Loaded {count} quests."));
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
                let speed = 7;
                let mut completed = false;
                loop {
                    let remaining = (needed - done).min(speed);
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
        ctx.request_repaint_after(Duration::from_millis(500));

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Discord Quest Manager");
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label("Token:");
                ui.add(egui::TextEdit::singleline(&mut self.token).password(true).desired_width(340.0));
                if ui.button("Load Quests").clicked() {
                    load_quests_bg(self.token.clone(), self.state.clone());
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.only_accepted, false, "All Quests");
                ui.selectable_value(&mut self.only_accepted, true, "Accepted Quests");
            });
            ui.separator();

            let (quests, logs, running) = {
                let s = self.state.lock().unwrap();
                (s.quests.clone(), s.logs.clone(), s.running)
            };

            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for q in quests {
                    if self.only_accepted && (!q.enrolled || q.completed || q.expired) {
                        continue;
                    }
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            ui.strong(&q.name);
                            ui.label(format!("[{}]", q.status));
                            ui.label(&q.task);
                        });
                        if q.needed > 0 {
                            let frac = (q.done as f32 / q.needed as f32).clamp(0.0, 1.0);
                            ui.add(egui::ProgressBar::new(frac).text(format!("{}/{}s", q.done, q.needed)));
                        }
                        if q.enrolled && !q.completed && !q.expired {
                            if ui.add_enabled(!running, egui::Button::new("Run Quest")).clicked() {
                                run_quest_bg(self.token.clone(), q.clone(), self.state.clone());
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
            });

            ui.separator();
            ui.label("Log:");
            egui::ScrollArea::vertical().max_height(120.0).stick_to_bottom(true).show(ui, |ui| {
                for line in logs {
                    ui.label(line);
                }
            });
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([580.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Discord Quest Manager",
        options,
        Box::new(|_cc| Ok(Box::new(QuestApp::new()))),
    )
}
