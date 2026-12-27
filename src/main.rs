//! 창 버전. 창을 닫으면 트레이에서 계속 재생한다.
#![windows_subsystem = "windows"]
use thundercap::{engine::{self, Settings}, lang::{self, tr}, record, video::{self, Mode}};
use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Sense, vec2};
use std::{path::PathBuf, sync::atomic::{AtomicBool, Ordering::Relaxed}, time::Duration};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent, menu::{Menu, MenuEvent, MenuItem}};
use windows::{Win32::{Foundation::*, System::Threading::CreateMutexW, UI::WindowsAndMessaging::*}, core::{HSTRING, w}};

const TITLE: &str = "ThunderCap";
const BG: Color32 = Color32::from_rgb(18, 20, 24);
const PANEL: Color32 = Color32::from_rgb(29, 32, 38);
const MUTED: Color32 = Color32::from_rgb(150, 157, 168);
const GREEN: Color32 = Color32::from_rgb(74, 214, 140);
const AMBER: Color32 = Color32::from_rgb(245, 185, 66);
const RED: Color32 = Color32::from_rgb(240, 92, 92);

static QUIT: AtomicBool = AtomicBool::new(false);

fn window() -> Option<HWND> { unsafe { FindWindowW(w!("Window Class"), &HSTRING::from(TITLE)).ok() } }

fn show_window() {
    if let Some(h) = window() {
        unsafe {
            _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
            _ = SetForegroundWindow(h);
        }
    }
}

#[derive(Clone, PartialEq)]
struct Prefs { lang: usize, volume: f32, exclusive: bool, output: Option<String>, input: String, device: String, video: Mode, hdr: bool, brightness: f32 }

const VIDEO: Mode = Mode { w: 2560, h: 1440, fps: 60 };

impl Prefs {
    fn path() -> PathBuf { PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("ThunderCap").join("settings.txt") }

    fn parse(text: &str) -> Self {
        let mut p = Self { lang: lang::system(), volume: 100.0, exclusive: false, output: None, input: engine::DEFAULT_INPUT.into(), device: video::DEFAULT_DEVICE.into(), video: VIDEO, hdr: true, brightness: 100.0 };
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            match k {
                "volume" => p.volume = v.parse::<f32>().ok().filter(|v| (0.0..=100.0).contains(v)).unwrap_or(p.volume),
                "lang" => p.lang = lang::parse(v).unwrap_or(p.lang),
                "exclusive" => p.exclusive = v == "true",
                "output" if !v.is_empty() => p.output = Some(v.into()),
                "input" if !v.is_empty() => p.input = v.into(),
                "device" if !v.is_empty() => p.device = v.into(),
                "video" => p.video = Mode::parse(v).unwrap_or(VIDEO),
                "hdr" => p.hdr = v != "false",
                "brightness" => p.brightness = v.parse::<f32>().ok().filter(|v| (25.0..=400.0).contains(v)).unwrap_or(p.brightness),
                _ => {}
            }
        }
        p
    }

    fn text(&self) -> String { format!("lang={}\nvolume={}\nexclusive={}\noutput={}\ninput={}\ndevice={}\nvideo={}\nhdr={}\nbrightness={}\n", lang::code(self.lang), self.volume, self.exclusive, self.output.as_deref().unwrap_or(""), self.input, self.device, self.video, self.hdr, self.brightness) }

    fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() { _ = std::fs::create_dir_all(d); }
        _ = std::fs::write(p, self.text());
    }
}

const AUTO: [&str; 4] = ["기본 (Live Gamer)", "Default (Live Gamer)", "既定 (Live Gamer)", "默认 (Live Gamer)"];

struct App { prefs: Prefs, saved: Prefs, lang: usize, mute: bool, inputs: Vec<String>, outputs: Vec<String>, devices: Vec<String>, level: f32, _tray: Option<TrayIcon> }

fn icon(n: u32) -> Vec<u8> {
    // 어두운 바탕에 막대 네 개
    let bars = [0.35, 0.75, 0.5, 0.9];
    (0..n * n).flat_map(|i| {
        let (x, y) = ((i % n) as f32 / n as f32, (i / n) as f32 / n as f32);
        let k = ((x - 0.12) / 0.2).floor();
        let on = (0.0..4.0).contains(&k) && (x - 0.12) - k * 0.2 < 0.13 && (y - 0.5).abs() < bars[k as usize] * 0.4;
        let c = if on { GREEN } else { PANEL };
        [c.r(), c.g(), c.b(), 255]
    }).collect()
}

fn tray(ctx: &egui::Context) -> Option<TrayIcon> {
    let (open, quit) = (MenuItem::new(tr(["열기", "Open", "開く", "打开"]), true, None), MenuItem::new(tr(["종료", "Quit", "終了", "退出"]), true, None));
    let menu = Menu::new();
    menu.append_items(&[&open, &quit]).ok()?;
    let (id, c) = (quit.id().clone(), ctx.clone());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == id {
            QUIT.store(true, Relaxed);
            show_window(); // 숨은 창은 닫기 요청을 처리하지 않을 수 있다
            c.request_repaint();
        } else { show_window(); }
    })));
    TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
        if matches!(e, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) { show_window(); }
    }));
    TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip(TITLE)
        .with_icon(Icon::from_rgba(icon(32), 32, 32).ok()?).build().ok()
}

/// 언어에 맞는 Windows 글꼴을 쓴다. 한글 장치 이름이 있을 수 있어 맑은 고딕은 항상 뒤에 둔다. 없으면 기본 글꼴로 표시된다.
fn fonts(ctx: &egui::Context, lang: usize) {
    let mut f = egui::FontDefinitions::default();
    for name in ["malgun.ttf", ["malgun.ttf", "malgun.ttf", "YuGothR.ttc", "msyh.ttc"][lang]] {
        if f.font_data.contains_key(name) { continue; }
        let Ok(b) = std::fs::read(format!(r"C:\Windows\Fonts\{name}")) else { continue };
        f.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(b)));
        // 일본어와 중국어 글꼴은 줄 높이가 커서 글자가 위로 밀린다. 줄 높이는 첫 글꼴을 따르므로 기본 글꼴 뒤에 둔다.
        let at = if lang > 1 { 1 } else { 0 };
        for fam in [FontFamily::Proportional, FontFamily::Monospace] { f.families.entry(fam).or_default().insert(at, name.into()); }
    }
    ctx.set_fonts(f);
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.visuals.panel_fill = BG;
        s.visuals.selection.bg_fill = Color32::from_rgb(36, 120, 80);
        s.visuals.slider_trailing_fill = true;
        s.spacing.item_spacing = vec2(8.0, 10.0);
        s.spacing.button_padding = vec2(10.0, 6.0);
        for (_, f) in s.text_styles.iter_mut() { f.size = f.size.max(14.0); }
    });
}

/// 장치 고르기. 첫 항목은 이름을 몰라도 되는 기본값이다. 펼칠 때 true
fn pick(ui: &mut egui::Ui, id: &str, title: &str, value: &mut String, auto: &str, auto_label: &str, list: &[String]) -> bool {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).color(MUTED));
        let label = |v: &str| if v == auto { auto_label.to_string() } else { v.to_string() };
        egui::ComboBox::from_id_salt(id).width(ui.available_width()).truncate().selected_text(label(value)).show_ui(ui, |ui| {
            for v in std::iter::once(auto).chain(list.iter().map(String::as_str)) { ui.selectable_value(value, v.to_string(), label(v)); }
        }).response.clicked()
    }).inner
}

impl App {
    fn settings(&self) -> Settings { Settings { input: self.prefs.input.clone(), output: self.prefs.output.clone(), exclusive: self.prefs.exclusive } }

    fn meter(&mut self, ui: &mut egui::Ui, peak: f32) {
        // -60dB부터 0dB까지. 올라갈 때는 바로, 내려갈 때는 천천히 움직인다.
        let now = if peak > 0.0 { ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
        self.level = now.max(self.level - 0.04);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, tr(["입력 크기", "Input level", "入力レベル", "输入电平"])));
        ui.painter().rect_filled(r, 4.0, PANEL);
        let c = if self.level > 0.97 { RED } else if self.level > 0.85 { AMBER } else { GREEN };
        if self.level > 0.0 { ui.painter().rect_filled(r.with_max_x(r.left() + r.width() * self.level), 4.0, c); }
    }

    fn video(&mut self, ui: &mut egui::Ui) {
        if pick(ui, "device", tr(["영상 장치", "Video device", "映像デバイス", "视频设备"]), &mut self.prefs.device, video::DEFAULT_DEVICE, tr(AUTO), &self.devices) && let Ok(d) = video::device_names() { self.devices = d; }
        video::set_device(&self.prefs.device);
        // HDR을 지원하지 않는 장치
        let no_hdr = video::modes(true).is_empty() && !video::modes(false).is_empty();
        let hdr = self.prefs.hdr && !no_hdr;
        let open = video::is_open();
        // 지원하지 않는 모드면 가까운 것으로 연다. 고른 값은 그대로 둔다.
        let modes = video::modes(hdr);
        let mode = if modes.contains(&self.prefs.video) { self.prefs.video } else { video::nearest(&modes, self.prefs.video).unwrap_or(self.prefs.video) };
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("video").width(ui.available_width() - 120.0).selected_text(mode.to_string()).show_ui(ui, |ui| {
                video::load_modes();
                for m in &modes { if ui.selectable_label(mode == *m, m.to_string()).clicked() { self.prefs.video = *m; } }
                if modes.is_empty() { ui.label(tr(["장치에서 읽는 중", "Reading from the device", "デバイスから読み込み中", "正在从设备读取"])); }
            });
            video::set_mode(mode, hdr);
            let text = if open { tr(["영상 닫기", "Close video", "映像を閉じる", "关闭画面"]) } else { tr(["영상 열기", "Open video", "映像を開く", "打开画面"]) };
            if ui.add_sized(vec2(ui.available_width(), 30.0), egui::Button::new(text)).clicked() {
                if open { video::request_close(); } else { video::open(mode, hdr); }
            }
        });
        ui.add_enabled(!no_hdr, egui::Checkbox::new(&mut self.prefs.hdr, tr(["게임기 HDR", "Console HDR", "ゲーム機のHDR", "游戏机 HDR"])))
            .on_hover_text(tr(["게임기의 HDR 설정과 같게 맞춥니다", "Match the HDR setting on your console", "ゲーム機のHDR設定に合わせてください", "请与游戏机的 HDR 设置保持一致"]));
        ui.horizontal(|ui| {
            ui.label(tr(["영상 밝기", "Brightness", "明るさ", "亮度"]));
            ui.spacing_mut().slider_width = ui.available_width() - 80.0;
            ui.add(egui::Slider::new(&mut self.prefs.brightness, 25.0..=400.0).logarithmic(true).fixed_decimals(0).suffix("%"));
        });
        video::set_brightness(self.prefs.brightness / 100.0);
        let s = video::stats();
        let text = if !s.error.is_empty() { s.error } else if !open { tr(["창이 따로 열립니다. 더블클릭이나 F11로 전체 화면", "Opens in its own window. Double-click or F11 for full screen", "別ウィンドウで開きます。ダブルクリックかF11で全画面", "在单独窗口中打开。双击或按 F11 全屏"]).into() } else if !s.live { tr(["연결하는 중", "Connecting", "接続中", "正在连接"]).into() }
            else { format!("{:.0}fps · {} {:.0}ms · {} {}", s.fps, tr(["지연", "latency", "遅延", "延迟"]), s.latency_ms, tr(["빠진 프레임", "dropped frames", "欠落フレーム", "丢帧"]), s.lost + s.skipped) };
        ui.label(RichText::new(text).size(12.5).color(MUTED));
        self.record(ui, mode, hdr);
    }

    fn record(&mut self, ui: &mut egui::Ui, mode: Mode, hdr: bool) {
        let (on, s) = (record::wanted(), record::status());
        ui.horizontal(|ui| {
            let text = if on { tr(["■ 녹화 중지", "■ Stop recording", "■ 録画停止", "■ 停止录制"]) } else { tr(["● 녹화", "● Record", "● 録画", "● 录制"]) };
            // 영상 창이 닫히는 중에 누르면 녹화 요청도 같이 지워진다
            if ui.add_enabled_ui(!video::is_closing(), |ui| ui.add_sized(vec2(130.0, 30.0), egui::Button::new(RichText::new(text).color(RED)))).inner.clicked() {
                record::set(!on);
                if !on { video::open(mode, hdr); } // 영상을 받아야 녹화할 수 있다
            }
            if let Some(t) = s.since {
                let n = t.elapsed().as_secs();
                ui.label(format!("{}:{:02}:{:02} · {}MB", n / 3600, n / 60 % 60, n % 60, s.bytes / 1_000_000));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(tr(["녹화 폴더", "Recordings", "録画フォルダー", "录制文件夹"])).clicked() {
                    _ = std::fs::create_dir_all(record::dir());
                    _ = std::process::Command::new("explorer").arg(record::dir()).spawn();
                }
            });
        });
        let text = if !s.error.is_empty() { s.error } else if s.since.is_some() && s.dropped > 0 { format!("{} {}", tr(["녹화에서 빠진 프레임", "Frames missing from the recording", "録画で欠落したフレーム", "录制丢帧"]), s.dropped) }
            else if s.since.is_none() && on { tr(["영상을 기다리는 중입니다. 아직 녹화되지 않습니다", "Waiting for video. Not recording yet", "映像を待っています。まだ録画していません", "正在等待画面，尚未录制"]).into() }
            else if s.since.is_none() && !s.saved.is_empty() { format!("{}: {}", tr(["저장했습니다", "Saved", "保存しました", "已保存"]), s.saved) }
            else { tr(["보이는 영상과 원래 음량의 소리를 저장합니다", "Saves the video as shown, with sound at its original volume", "表示中の映像と元の音量の音声を保存します", "保存显示的画面和原始音量的声音"]).into() };
        ui.label(RichText::new(text).size(12.5).color(MUTED));
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let (info, st) = (engine::info(), engine::stats());
        let (color, text) = if !info.error.is_empty() { (RED, info.error.as_str()) } else if !st.live { (AMBER, tr(["입력 신호를 기다리는 중", "Waiting for input", "入力信号を待っています", "正在等待输入信号"])) }
            else if self.mute { (AMBER, tr(["음소거", "Muted", "ミュート中", "已静音"])) } else { (GREEN, tr(["재생 중", "Playing", "再生中", "正在播放"])) };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, color);
            ui.add(egui::Label::new(RichText::new(text).size(15.0)).truncate());
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new(if st.live { format!("{:.0}", st.latency_ms) } else { "--".into() }).font(FontId::proportional(44.0)).strong());
            ui.label(RichText::new(tr(["ms 지연", "ms latency", "ms 遅延", "ms 延迟"])).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("lang").width(80.0).selected_text(lang::NAMES[self.prefs.lang]).show_ui(ui, |ui| {
                    for (i, n) in lang::NAMES.iter().enumerate() { ui.selectable_value(&mut self.prefs.lang, i, *n); }
                });
            });
        });
        if self.prefs.lang != self.lang {
            self.lang = self.prefs.lang;
            lang::set(self.lang);
            fonts(ui.ctx(), self.lang);
            video::retitle();
            self._tray = None; // 메뉴를 새 언어로 다시 만든다
            self._tray = tray(ui.ctx());
        }
        self.meter(ui, if st.live { st.peak } else { 0.0 });
        ui.add_space(6.0);

        ui.label(RichText::new(tr(["음량", "Volume", "音量", "音量"])).color(MUTED));
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = ui.available_width() - 150.0;
            let s = ui.add(egui::Slider::new(&mut self.prefs.volume, 0.0..=100.0).fixed_decimals(0).suffix("%"));
            if s.changed() { self.mute = false; }
            ui.toggle_value(&mut self.mute, tr(["음소거", "Mute", "ミュート", "静音"]));
        });
        engine::set_gain(if self.mute { 0.0 } else { self.prefs.volume / 100.0 });

        let mut out = self.prefs.output.clone().unwrap_or_default();
        let a = pick(ui, "input", tr(["입력 장치", "Input device", "入力デバイス", "输入设备"]), &mut self.prefs.input, engine::DEFAULT_INPUT, tr(AUTO), &self.inputs);
        let b = pick(ui, "output", tr(["출력 장치", "Output device", "出力デバイス", "输出设备"]), &mut out, "", tr(["Windows 기본 출력", "Windows default output", "Windowsの既定の出力", "Windows 默认输出"]), &self.outputs);
        self.prefs.output = (!out.is_empty()).then_some(out);
        if (a || b) && let Ok((i, o)) = engine::device_names() { (self.inputs, self.outputs) = (i, o); }

        ui.checkbox(&mut self.prefs.exclusive, tr(["초저지연", "Ultra-low latency", "超低遅延", "超低延迟"]));
        let hint = if self.prefs.exclusive && st.live && !info.exclusive { tr(["이 장치는 초저지연을 지원하지 않아 일반 모드로 재생합니다", "This device does not support ultra-low latency, so normal mode is used", "このデバイスは超低遅延に対応していないため、通常モードで再生します", "该设备不支持超低延迟，已使用普通模式播放"]) }
            else { tr(["켜면 지연이 줄고, 다른 프로그램 소리는 나오지 않습니다", "Reduces latency, but other programs will be silent", "遅延が減りますが、他のプログラムの音は出なくなります", "开启后延迟更低，但其他程序将没有声音"]) };
        ui.label(RichText::new(hint).size(12.5).color(MUTED));
        engine::configure(self.settings());

        ui.separator();
        self.video(ui);

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} {} · {} {}", tr(["끊김", "Dropouts", "途切れ", "中断"]), st.underruns, tr(["늦은 처리", "Late", "処理遅れ", "处理超时"]), st.late)).size(12.5).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(tr(["로그 폴더", "Log folder", "ログフォルダー", "日志文件夹"])).clicked() { _ = std::process::Command::new("explorer").arg(thundercap::log::dir()).spawn(); }
            });
        });
        ui.label(RichText::new(tr(["창을 닫아도 계속 재생됩니다 (종료: 트레이 우클릭)", "Keeps playing when closed (quit: right-click the tray icon)", "閉じても再生は続きます (終了: トレイを右クリック)", "关闭窗口后仍会继续播放（退出：右键单击托盘图标）"])).size(12.5).color(MUTED));
    }
}

impl eframe::App for App {
    // 최소화된 창에서는 ui가 불리지 않으므로 닫기 처리는 여기서 한다.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if QUIT.load(Relaxed) {
            self.prefs.save();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if ctx.input(|i| i.viewport().close_requested()) && self._tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if let Some(h) = window() { unsafe { _ = ShowWindow(h, SW_HIDE); } }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(20.0)).show(ui, |ui| egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui)));
        if self.prefs != self.saved && !ctx.input(|i| i.pointer.any_down()) { self.prefs.save(); self.saved = self.prefs.clone(); }
        // 숨기거나 최소화하면 화면을 그리지 않는다.
        if window().is_some_and(|h| unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }) { ctx.request_repaint_after(Duration::from_millis(50)); }
    }
}

fn main() -> eframe::Result {
    // 이미 실행 중이면 그 창을 보여 준다. 창이 없으면 종료 중이므로 끝나기를 기다렸다가 시작한다.
    let _once = unsafe { CreateMutexW(None, false, w!("thundercap")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        for _ in 0..20 {
            if window().is_some() { show_window(); return Ok(()); }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    let args: Vec<String> = std::env::args().collect();
    let mut prefs = Prefs::parse(&std::fs::read_to_string(Prefs::path()).unwrap_or_default());
    if let Some(i) = args.iter().position(|a| a == "--in").and_then(|i| args.get(i + 1)) { prefs.input = i.clone(); }
    lang::set(prefs.lang);
    // 목록을 펼친 뒤에 채우면 펼친 크기가 처음 줄 수에 맞춰져 작게 보인다. 펼칠 때마다 다시 읽는다.
    let (inputs, outputs) = engine::device_names().unwrap_or_default();
    let mut app = App { lang: prefs.lang, saved: prefs.clone(), prefs, mute: false, inputs, outputs, devices: video::device_names().unwrap_or_default(), level: 0.0, _tray: None };
    engine::set_gain(app.prefs.volume / 100.0);
    engine::start(app.settings());
    video::set_device(&app.prefs.device); // 목록을 처음 펼칠 때 바로 보이도록 미리 읽는다

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([400.0, 750.0]).with_min_inner_size([360.0, 400.0])
            .with_icon(egui::IconData { rgba: icon(64), width: 64, height: 64 }),
        ..Default::default()
    };
    let r = eframe::run_native(TITLE, options, Box::new(|cc| {
        fonts(&cc.egui_ctx, app.lang);
        style(&cc.egui_ctx);
        app._tray = tray(&cc.egui_ctx);
        Ok(Box::new(app))
    }));
    video::close();
    record::wait();
    engine::stop();
    r
}

#[cfg(test)]
mod tests {
    use super::{Mode, Prefs, VIDEO};

    #[test]
    fn prefs_round_trip_and_reject_bad_values() {
        let p = Prefs { lang: 2, volume: 35.0, exclusive: true, output: Some("스피커(A=B)".into()), input: "라인(X)".into(), device: "USB Video".into(), video: Mode { w: 1920, h: 1080, fps: 120 }, hdr: false, brightness: 180.0 };
        assert!(Prefs::parse(&p.text()) == p);
        assert!(Prefs::parse("volume=900\nexclusive=?\noutput=\nvideo=x\nbrightness=0\n쓰레기") == Prefs { lang: super::lang::system(), volume: 100.0, exclusive: false, output: None, input: super::engine::DEFAULT_INPUT.into(), device: super::video::DEFAULT_DEVICE.into(), video: VIDEO, hdr: true, brightness: 100.0 });
    }
}
