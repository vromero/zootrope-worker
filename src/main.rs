#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod update;
mod worker;

use gpui_kit::assets::Assets;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    form::{Field, Form},
    input::{Input, InputState},
    *,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    server_url: String,
    worker_name: String,
    comfy_url: String,
    blender_host: String,
    blender_port: String,
    workspace_root: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url: "http://127.0.0.1:9000".into(),
            worker_name: env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows worker".into()),
            comfy_url: "http://host.docker.internal:8188".into(),
            blender_host: "host.docker.internal".into(),
            blender_port: "9876".into(),
            workspace_root: "Z:\\".into(),
        }
    }
}

fn local_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join("AppData/Local")
        })
        .join("Zootrope")
}

fn settings_path() -> PathBuf {
    local_dir().join("worker-ui.json")
}

fn worker_config_path() -> PathBuf {
    local_dir().join("worker.json")
}

fn load_settings() -> Settings {
    fs::read(settings_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn new_input(
    window: &mut Window,
    cx: &mut Context<WorkerApp>,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

pub struct WorkerApp {
    server_url: Entity<InputState>,
    worker_name: Entity<InputState>,
    pairing: Option<Arc<AtomicBool>>,
    comfy_url: Entity<InputState>,
    blender_host: Entity<InputState>,
    blender_port: Entity<InputState>,
    workspace_root: Entity<InputState>,
    status: SharedString,
    running: Option<Arc<AtomicBool>>,
    paired_worker: Option<String>,
    paired_server: Option<String>,
    pairing_file_exists: bool,
    advanced_open: bool,
    snapshot: Option<worker::Snapshot>,
    last_check_in: Option<Instant>,
    started_at: Option<Instant>,
    available_update: Option<update::Update>,
    update_status: SharedString,
    update_checking: bool,
    update_confirming: bool,
    update_installing: bool,
}

impl WorkerApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = load_settings();
        let pairing_path = worker_config_path();
        let pairing_file_exists = pairing_path.exists();
        let mut app = Self {
            server_url: new_input(window, cx, "http://zootrope:9000", &settings.server_url),
            worker_name: new_input(window, cx, "My Windows PC", &settings.worker_name),
            pairing: None,
            comfy_url: new_input(
                window,
                cx,
                "http://host.docker.internal:8188",
                &settings.comfy_url,
            ),
            blender_host: new_input(window, cx, "host.docker.internal", &settings.blender_host),
            blender_port: new_input(window, cx, "9876", &settings.blender_port),
            workspace_root: new_input(window, cx, "Z:\\", &settings.workspace_root),
            status: "Pair this PC using your default browser.".into(),
            running: None,
            paired_worker: None,
            paired_server: None,
            pairing_file_exists,
            advanced_open: false,
            snapshot: None,
            last_check_in: None,
            started_at: None,
            available_update: None,
            update_status: "".into(),
            update_checking: false,
            update_confirming: false,
            update_installing: false,
        };
        if pairing_file_exists {
            app.start_worker(worker::load_config(&pairing_path), cx);
        }
        app.check_update(false, cx);
        cx.spawn(async move |app, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(86_400))
                    .await;
                if app
                    .update(cx, |this, cx| this.check_update(false, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        app
    }

    fn check_update(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update_checking || self.update_installing || self.update_confirming {
            return;
        }
        self.update_checking = true;
        if manual {
            self.update_status = "Checking for updates…".into();
        }
        let check = cx.background_executor().spawn(async { update::check() });
        cx.spawn(async move |app, cx| {
            let result = check.await;
            let _ = app.update(cx, |this, cx| {
                this.update_checking = false;
                match result {
                    Ok(update) => {
                        this.update_status = if manual && update.is_none() {
                            "You’re running the latest worker.".into()
                        } else {
                            "".into()
                        };
                        this.available_update = update;
                    }
                    Err(error) if manual => {
                        this.update_status = format!("Could not check for updates. {error}").into()
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        if !self.update_confirming
            || self.running.is_some()
            || self.pairing.is_some()
            || self.update_installing
        {
            return;
        }
        let Some(update) = self.available_update.clone() else {
            return;
        };
        self.update_confirming = false;
        self.update_installing = true;
        self.update_status = "Downloading and verifying the update…".into();
        let install = cx
            .background_executor()
            .spawn(async move { update::prepare_install(&update) });
        cx.spawn(async move |app, cx| {
            let result = install.await;
            let _ = app.update(cx, |this, cx| match result {
                Ok(()) => cx.quit(),
                Err(error) => {
                    this.update_installing = false;
                    this.update_status = format!("Could not install the update. {error} You can download it from the release page.").into();
                    cx.notify();
                }
            });
        }).detach();
        cx.notify();
    }

    fn updates(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut section = card().gap_2().child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(format!("Worker version {}", update::VERSION))
                .child(
                    Button::new("check-worker-update")
                        .label("Check for updates")
                        .disabled(
                            self.update_checking
                                || self.update_installing
                                || self.update_confirming,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.check_update(true, cx))),
                ),
        );
        if let Some(update) = &self.available_update {
            let release_url = update.release_url();
            section = section
                .child(format!("Version {} is available.", update.version))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("worker-release-notes")
                                .label("View release")
                                .on_click(
                                    cx.listener(move |_, _, _, cx| cx.open_url(&release_url)),
                                ),
                        )
                        .child(
                            Button::new("offer-worker-update")
                                .label("Install update")
                                .disabled(
                                    self.running.is_some()
                                        || self.pairing.is_some()
                                        || self.update_installing
                                        || self.update_confirming
                                        || self.update_checking,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.update_confirming = true;
                                    cx.notify();
                                })),
                        ),
                );
            if self.running.is_some() {
                section = section.child("Stop the worker before installing the update.");
            }
        }
        if self.update_confirming {
            section = section
                .child("Download the update and restart the app to install it?")
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("confirm-worker-update")
                                .primary()
                                .label("Download and install")
                                .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
                        )
                        .child(Button::new("defer-worker-update").label("Later").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.update_confirming = false;
                                cx.notify();
                            }),
                        )),
                );
        }
        if !self.update_status.is_empty() {
            section = section.child(self.update_status.clone());
        }
        section
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn save_settings(&self, cx: &App) -> Result<Settings, String> {
        let settings = Settings {
            server_url: Self::value(&self.server_url, cx)
                .trim()
                .trim_end_matches('/')
                .to_string(),
            worker_name: Self::value(&self.worker_name, cx).trim().to_string(),
            comfy_url: Self::value(&self.comfy_url, cx).trim().to_string(),
            blender_host: Self::value(&self.blender_host, cx).trim().to_string(),
            blender_port: Self::value(&self.blender_port, cx).trim().to_string(),
            workspace_root: Self::value(&self.workspace_root, cx).trim().to_string(),
        };
        if settings.server_url.is_empty() || settings.worker_name.is_empty() {
            return Err("Enter the Zootrope address and a name for this worker.".into());
        }
        settings
            .blender_port
            .parse::<u16>()
            .map_err(|_| "Blender port must be a number between 1 and 65535.".to_string())?;
        fs::create_dir_all(local_dir())
            .map_err(|error| format!("Could not create settings folder: {error}"))?;
        fs::write(
            settings_path(),
            serde_json::to_vec_pretty(&settings).unwrap(),
        )
        .map_err(|error| format!("Could not save settings: {error}"))?;
        Ok(settings)
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some()
            || self.pairing.is_some()
            || self.update_installing
            || self.update_confirming
        {
            return;
        }

        let path = worker_config_path();
        if path.exists() {
            self.start_worker(worker::load_config(&path), cx);
            return;
        }
        let pairing = self.save_settings(cx).and_then(|settings| {
            worker::prepare_pairing(&worker::Settings {
                server_url: settings.server_url,
                worker_name: settings.worker_name,
                comfy_url: settings.comfy_url,
                blender_host: settings.blender_host,
                blender_port: settings.blender_port.parse().unwrap_or(9876),
                workspace_root: settings.workspace_root,
            })
        });
        let pairing = match pairing {
            Ok(pairing) => pairing,
            Err(error) => {
                self.status = error.into();
                cx.notify();
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.pairing = Some(cancel.clone());
        self.status = "Approve this worker in your browser. It will start automatically.".into();
        cx.open_url(pairing.url.as_str());
        let task = thread::spawn(move || worker::pair(pairing, &path, &cancel));
        cx.spawn(async move |app, cx| {
            while !task.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
            let config = task
                .join()
                .unwrap_or_else(|_| Err("Pairing ended unexpectedly.".into()));
            let _ = app.update(cx, |this, cx| {
                let canceled = this
                    .pairing
                    .take()
                    .is_some_and(|cancel| cancel.load(Ordering::Relaxed));
                match config {
                    Ok(config) if canceled => {
                        this.remember_pairing(&config);
                        this.status =
                            "Pairing completed. Start the worker when you’re ready.".into();
                        cx.notify();
                    }
                    result => this.start_worker(result, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn remember_pairing(&mut self, config: &worker::WorkerConfig) {
        self.paired_worker = Some(config.name.clone());
        self.paired_server = Some(config.server_url.clone());
        self.pairing_file_exists = true;
    }

    fn start_worker(
        &mut self,
        worker_config: Result<worker::WorkerConfig, String>,
        cx: &mut Context<Self>,
    ) {
        match worker_config {
            Ok(worker_config) => {
                self.remember_pairing(&worker_config);
                let stop = Arc::new(AtomicBool::new(false));
                let worker_stop = stop.clone();
                let (updates, receiver) = mpsc::channel();
                let task = thread::spawn(move || worker::run(worker_config, worker_stop, updates));
                self.running = Some(stop);
                self.snapshot = None;
                self.last_check_in = None;
                self.started_at = Some(Instant::now());
                self.status = "Worker started and checking in with Zootrope.".into();
                cx.spawn(async move |app, cx| {
                    while !task.is_finished() {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if app
                            .update(cx, |this, cx| {
                                for snapshot in receiver.try_iter() {
                                    if snapshot.heartbeat.is_ok() {
                                        this.last_check_in = Some(Instant::now());
                                    }
                                    this.snapshot = Some(snapshot);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    let result = task
                        .join()
                        .unwrap_or_else(|_| Err("The worker exited unexpectedly.".into()));
                    let _ = app.update(cx, |this, cx| {
                        this.running = None;
                        this.status = match result {
                            Ok(()) => "Worker stopped. Your pairing is saved on this PC.".into(),
                            Err(error) => error.into(),
                        };
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(error) => self.status = error.into(),
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.status = match self.running.as_ref() {
            Some(stop) => {
                stop.store(true, Ordering::Relaxed);
                "Stopping the worker…".into()
            }
            None => "Worker is not running".into(),
        };
        cx.notify();
    }

    fn reset_pairing(&mut self, cx: &mut Context<Self>) {
        self.status = match fs::remove_file(worker_config_path()) {
            Ok(()) => {
                self.paired_worker = None;
                self.paired_server = None;
                self.pairing_file_exists = false;
                "Pairing cleared. Open the browser to connect again.".into()
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.paired_worker = None;
                self.paired_server = None;
                self.pairing_file_exists = false;
                "No saved pairing was found. Open the browser to connect.".into()
            }
            Err(error) => format!("Could not clear pairing: {error}").into(),
        };
        cx.notify();
    }
}

impl Drop for WorkerApp {
    fn drop(&mut self) {
        if let Some(cancel) = &self.pairing {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(stop) = self.running.as_ref() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

const INK: u32 = 0x20243d;
const MUTED: u32 = 0x535d76;
const ACCENT: u32 = 0x4d40ab;

fn card() -> Div {
    v_flex()
        .gap_2()
        .p_4()
        .rounded_xl()
        .border_1()
        .border_color(rgb(0xdfe3ef))
        .bg(rgb(0xffffff))
}

fn hint(label: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(MUTED)).child(label.into())
}

fn badge(label: &'static str, color: u32, background: u32) -> Div {
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .rounded_full()
        .px_3()
        .py_1()
        .bg(rgb(background))
        .text_color(rgb(color))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
        .child(label)
}

fn service(
    name: &'static str,
    address: &'static str,
    available: Option<bool>,
    monitoring: bool,
) -> Div {
    let status = match available {
        Some(true) => badge("Available", 0x146454, 0xe2f5ec),
        Some(false) => badge("Unavailable", 0x9a4028, 0xfcece5),
        None if monitoring => badge("Checking", MUTED, 0xeff1fa),
        None => badge("Not checked", MUTED, 0xeff1fa),
    };
    h_flex()
        .w_full()
        .flex_wrap()
        .justify_between()
        .gap_2()
        .child(
            v_flex()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(hint(address)),
        )
        .child(status)
}

fn elapsed(since: Instant) -> String {
    let seconds = since.elapsed().as_secs();
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60)
    } else if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

impl WorkerApp {
    fn monitor(&self, actions: Div, setup: Option<Div>) -> Div {
        let running = self.running.is_some();
        let snapshot = self.snapshot.as_ref().filter(|_| running);
        let memory = snapshot.and_then(|snapshot| snapshot.gpu_memory);
        let queue = snapshot.and_then(|snapshot| snapshot.queue);
        let last_check_in = self
            .last_check_in
            .map(|time| format!("{} ago", elapsed(time)))
            .unwrap_or_else(|| "Awaiting first check-in".into());
        let uptime = self.started_at.map(elapsed).unwrap_or_default();
        let detail = snapshot.and_then(|snapshot| snapshot.heartbeat.as_ref().err());

        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(0x242044))
                    .text_color(rgb(0xffffff))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xc9bffc))
                            .child("Worker overview"),
                    )
                    .child(
                        div().text_2xl().font_weight(FontWeight::BOLD).child(
                            self.paired_worker
                                .clone()
                                .unwrap_or_else(|| "This PC".into()),
                        ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xe1dcf4))
                            .children(self.paired_server.clone()),
                    )
                    .when(running, |overview| {
                        overview.child(
                            h_flex()
                                .flex_wrap()
                                .gap_4()
                                .mt_2()
                                .child(
                                    v_flex()
                                        .child("Session uptime")
                                        .child(div().font_weight(FontWeight::BOLD).child(uptime)),
                                )
                                .child(v_flex().child("Last successful check-in").child(
                                    div().font_weight(FontWeight::BOLD).child(last_check_in),
                                )),
                        )
                    })
                    .when_some(detail.filter(|_| running), |this, error| {
                        this.child(
                            div()
                                .mt_2()
                                .text_sm()
                                .text_color(rgb(0xffcab7))
                                .child(error.clone()),
                        )
                    })
                    .when(!running, |overview| {
                        overview.child(
                            div()
                                .mt_2()
                                .text_sm()
                                .text_color(rgb(0xe1dcf4))
                                .child(self.status.clone()),
                        )
                    }),
            )
            .children(setup)
            .child(
                card()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("Local services"),
                    )
                    .child(service(
                        "ComfyUI",
                        "127.0.0.1:8188",
                        snapshot.map(|s| s.comfyui),
                        running,
                    ))
                    .child(div().h(px(1.)).bg(rgb(0xe8eaf2)))
                    .child(service(
                        "Blender bridge",
                        "127.0.0.1:9876",
                        snapshot.map(|s| s.blender),
                        running,
                    )),
            )
            .child(
                card()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("ComfyUI usage"),
                    )
                    .child(hint(match queue {
                        Some((running, pending)) => {
                            format!("{running} running · {pending} queued")
                        }
                        None if !running => "Usage appears when the worker is running.".into(),
                        None if snapshot.is_none() => "Checking the job queue…".into(),
                        None => "Job queue unavailable".into(),
                    }))
                    .child(
                        div().text_xl().font_weight(FontWeight::SEMIBOLD).child(
                            memory
                                .map(|(used, total)| {
                                    let gib = 1024_f64.powi(3);
                                    format!(
                                        "{:.1} / {:.1} GiB",
                                        used as f64 / gib,
                                        total as f64 / gib
                                    )
                                })
                                .unwrap_or_else(|| "— / — GiB".into()),
                        ),
                    )
                    .child(
                        div()
                            .h_2()
                            .rounded_full()
                            .overflow_hidden()
                            .bg(rgb(0xece9fa))
                            .when_some(memory, |track, (used, total)| {
                                let fraction = used as f32 / total as f32;
                                track.child(div().h_full().w(relative(fraction)).bg(rgb(ACCENT)))
                            }),
                    )
                    .child(hint(if memory.is_some() {
                        "Used VRAM on the first GPU reported by ComfyUI"
                    } else if running && snapshot.is_none() {
                        "Checking GPU memory…"
                    } else {
                        "GPU memory unavailable"
                    })),
            )
            .child(actions)
    }
}

impl Render for WorkerApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_running = self.running.is_some();
        let is_paired = self.paired_worker.is_some();
        let stopping = self
            .running
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed));
        let status_badge = if stopping {
            badge("Stopping", 0x88520f, 0xfef0d8)
        } else if is_running {
            match self.snapshot.as_ref().map(|snapshot| &snapshot.heartbeat) {
                Some(Ok(())) => badge("Connected", 0x146454, 0xe2f5ec),
                Some(Err(_)) => badge("Retrying", 0x9a4028, 0xfcece5),
                None => badge("Connecting", ACCENT, 0xebe7fa),
            }
        } else if self.pairing.is_some() {
            badge("Pairing", ACCENT, 0xebe7fa)
        } else if is_paired {
            badge("Stopped", MUTED, 0xeff1fa)
        } else {
            badge("Unpaired", ACCENT, 0xebe7fa)
        };
        let primary_action = if is_running {
            Button::new("stop-worker")
                .label(if stopping {
                    "Stopping…"
                } else {
                    "Stop worker"
                })
                .disabled(stopping)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        } else if let Some(cancel) = self.pairing.as_ref() {
            Button::new("cancel-pairing")
                .label("Cancel pairing")
                .disabled(cancel.load(Ordering::Relaxed))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(cancel) = &this.pairing {
                        cancel.store(true, Ordering::Relaxed);
                        this.status = "Canceling pairing…".into();
                        cx.notify();
                    }
                }))
        } else {
            Button::new("connect-worker")
                .primary()
                .disabled(self.update_installing || self.update_confirming)
                .label(if is_paired {
                    "Start worker"
                } else {
                    "Pair in browser"
                })
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let mut actions = h_flex().flex_wrap().gap_2().child(primary_action);
        if self.pairing_file_exists && !is_running {
            actions = actions.child(
                Button::new("reset-pairing")
                    .disabled(self.update_installing || self.update_confirming)
                    .label("Re-pair this PC")
                    .on_click(cx.listener(|this, _, _, cx| this.reset_pairing(cx))),
            );
        }

        let page = div()
            .id("worker-page")
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0xf3f4fa))
            .text_color(rgb(INK))
            .child(
                h_flex()
                    .px_6()
                    .py_4()
                    .border_b_1()
                    .border_color(rgb(0xe2e5f0))
                    .bg(rgb(0xffffff))
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .size_8()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_lg()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(0xffffff))
                                    .font_weight(FontWeight::BOLD)
                                    .child("Z"),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .child("Zootrope Worker"),
                            ),
                    )
                    .child(status_badge),
            );
        let setup = (!is_paired).then(|| {
            card()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .child("Connect to Zootrope"),
                )
                .child(
                    Form::new()
                        .child(
                            Field::new()
                                .label("Zootrope address")
                                .child(Input::new(&self.server_url)),
                        )
                        .child(
                            Field::new()
                                .label("Name for this PC")
                                .child(Input::new(&self.worker_name)),
                        ),
                )
                .when(self.advanced_open, |panel| {
                    panel.child(
                        Form::new()
                            .child(
                                Field::new()
                                    .label("ComfyUI address")
                                    .child(Input::new(&self.comfy_url)),
                            )
                            .child(
                                Field::new()
                                    .label("Blender bridge host")
                                    .child(Input::new(&self.blender_host)),
                            )
                            .child(
                                Field::new()
                                    .label("Blender bridge port")
                                    .child(Input::new(&self.blender_port)),
                            )
                            .child(
                                Field::new()
                                    .label("Shared project folder")
                                    .child(Input::new(&self.workspace_root)),
                            ),
                    )
                })
                .child(
                    Button::new("toggle-service-settings")
                        .label(if self.advanced_open {
                            "Hide service settings"
                        } else {
                            "Service settings"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.advanced_open = !this.advanced_open;
                            cx.notify();
                        })),
                )
        });
        page.child(
            v_flex()
                .p_6()
                .gap_3()
                .child(self.monitor(actions, setup))
                .child(self.updates(cx)),
        )
    }
}

fn write_license_notices() -> bool {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--write-license-notices")) {
        return false;
    }
    let result = args
        .next()
        .ok_or_else(|| std::io::Error::other("Missing notice output path."))
        .and_then(|path| {
            use std::io::Write;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?;
            for section in [
                include_bytes!("../NOTICE").as_slice(),
                b"\n".as_slice(),
                include_bytes!("../LICENSE").as_slice(),
                b"\n".as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/worker-notices.txt")).as_slice(),
            ] {
                output.write_all(section)?;
            }
            Ok(())
        });
    if let Err(error) = result {
        eprintln!("Could not write license notices: {error}");
        std::process::exit(1);
    }
    true
}

fn main() {
    if write_license_notices() {
        return;
    }
    if update::handle_args() {
        return;
    }
    gpui_kit::application().with_assets(Assets).run(|cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Light, None, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(560.), px(800.)), cx)),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| WorkerApp::new(window, cx))
        })
        .expect("Could not open the Zootrope worker window");
        update::finish_install();
    });
}
