//! 캡처보드 영상 창. 압축하지 않은 NV12(HDR은 P010) 프레임을 받아 GPU로 바로 그린다.
//! 창 스레드(메시지, 로그)와 그리기 스레드(수신, 업로드, 표시)로 나뉘고 소리와는 독립적이다.
use crate::{lang::tr, log, record::{self, Recorder}};
use std::{fmt, ffi::c_void, sync::{Mutex, atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::Relaxed}, mpsc}, thread, time::{Duration, Instant}};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct3D::{Fxc::D3DCompile, *}, Direct3D11::*, Dxgi::{Common::*, *}, Gdi::*},
        Media::MediaFoundation::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW, Performance::*, Power::*, Threading::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

/// 처음 쓰는 영상 장치. 이름의 일부만 맞으면 된다.
pub const DEFAULT_DEVICE: &str = "Live Gamer";
const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const WM_FINISHED: u32 = WM_APP + 1;

static DEVICE: Mutex<String> = Mutex::new(String::new());
static OPEN: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static RESTART: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// 화면 모드와 HDR 여부. HDR은 10비트로 받는다.
static MODE: Mutex<(Mode, bool)> = Mutex::new((Mode { w: 2560, h: 1440, fps: 60 }, false));
/// 밝기 배율(f32 비트)
static BRIGHT: AtomicU32 = AtomicU32::new(1f32.to_bits());
static ERROR: Mutex<String> = Mutex::new(String::new());
/// 캡처보드가 지원하는 모드와 HDR 여부. 큰 해상도, 높은 프레임 순서
static MODES: Mutex<Vec<(Mode, bool)>> = Mutex::new(Vec::new());
static LOADING: AtomicBool = AtomicBool::new(false);
/// 창 안쪽 크기(가로 << 32 | 세로)
static SIZE: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// 보드에서 오지 않은 프레임
static LOST: AtomicU64 = AtomicU64::new(0);
/// 왔지만 더 새로운 프레임이 있어 그리지 않은 것
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static LAT_SUM_US: AtomicU64 = AtomicU64::new(0);
static LAT_MAX_US: AtomicU64 = AtomicU64::new(0);
/// 최근 1초의 상태(창 스레드가 갱신)
static RECENT: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0));

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mode { pub w: u32, pub h: u32, pub fps: u32 }

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}x{} {}fps", self.w, self.h, self.fps) }
}

impl Mode {
    /// Display로 쓴 문자열을 되읽는다.
    pub fn parse(s: &str) -> Option<Self> {
        let (size, fps) = s.strip_suffix("fps")?.split_once(' ')?;
        let (w, h) = size.split_once('x')?;
        let m = Self { w: w.parse().ok()?, h: h.parse().ok()?, fps: fps.parse().ok()? };
        (m.w > 0 && m.h > 0 && m.fps > 0).then_some(m)
    }
}

pub struct Stats { pub live: bool, pub fps: f64, pub latency_ms: f64, pub lost: u64, pub skipped: u64, pub error: String }

pub fn is_open() -> bool { OPEN.load(Relaxed) }
pub fn is_closing() -> bool { is_open() && STOP.load(Relaxed) }

pub fn stats() -> Stats {
    let (fps, latency_ms) = *RECENT.lock().unwrap();
    Stats { live: LIVE.load(Relaxed), fps, latency_ms, lost: LOST.load(Relaxed), skipped: SKIPPED.load(Relaxed), error: ERROR.lock().unwrap().clone() }
}

/// 화면 모드를 바꾼다. 재생 중이면 다시 연결한다. 창을 열지는 않는다.
pub fn set_mode(mode: Mode, hdr: bool) {
    let mut m = MODE.lock().unwrap();
    if *m != (mode, hdr) { *m = (mode, hdr); RESTART.store(true, Relaxed); }
}

/// 영상 장치를 바꾼다. 재생 중이면 다시 연결한다.
pub fn set_device(part: &str) {
    {
        let mut d = DEVICE.lock().unwrap();
        if *d == part { return; }
        *d = part.into();
        MODES.lock().unwrap().clear();
        ERROR.lock().unwrap().clear();
        RESTART.store(true, Relaxed);
    }
    load_modes();
}

/// 1.0이 기본. 재생 중에도 바로 반영된다.
pub fn set_brightness(b: f32) { BRIGHT.store(b.to_bits(), Relaxed); }

pub fn open(mode: Mode, hdr: bool) {
    set_mode(mode, hdr);
    if OPEN.swap(true, Relaxed) { return; }
    ERROR.lock().unwrap().clear();
    STOP.store(false, Relaxed);
    RESTART.store(false, Relaxed);
    thread::spawn(|| {
        if let Err(e) = window_thread() { log::line("영상오류", &e.to_string()); *ERROR.lock().unwrap() = e.to_string(); }
        record::set(false);
        WINDOW.store(0, Relaxed);
        LIVE.store(false, Relaxed);
        OPEN.store(false, Relaxed);
    });
}

/// 닫기를 요청하고 바로 돌아온다. 캡처보드를 반납한 뒤 창이 없어진다.
pub fn request_close() { STOP.store(true, Relaxed); }

/// 닫힐 때까지 최대 2초 기다린다. 프로그램을 끝낼 때 쓴다.
pub fn close() {
    request_close();
    for _ in 0..200 {
        if !is_open() { return; }
        thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------- 창

fn title() -> HSTRING { tr(["캡처보드 영상", "Capture video", "キャプチャ映像", "采集画面"]).into() }

/// 언어를 바꾼 뒤 창 제목을 다시 쓴다.
pub fn retitle() {
    let h = WINDOW.load(Relaxed);
    if h != 0 { unsafe { _ = SetWindowTextW(HWND(h as *mut c_void), &title()); } }
}

fn window_thread() -> Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("capture-video");
        let wc = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc); // 두 번째부터는 이미 등록되어 실패하지만 그대로 쓸 수 있다
        let m = MODE.lock().unwrap().0;
        let mut r = RECT { left: 0, top: 0, right: 1280, bottom: (1280 * m.h / m.w) as i32 };
        AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0))?;
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), class, &title(), WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, r.right - r.left, r.bottom - r.top, None, None, Some(inst), None)?;
        WINDOW.store(h.0 as isize, Relaxed);
        _ = ShowWindow(h, SW_SHOW);
        SetTimer(Some(h), 1, 1000, None);
        let raw = h.0 as isize;
        let render = thread::spawn(move || render_thread(raw));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() { DispatchMessageW(&msg); }
        _ = render.join();
        Ok(())
    }
}

/// 전체 화면이 아닐 때는 None, 전체 화면이면 돌아갈 위치
static RESTORE: Mutex<Option<WINDOWPLACEMENT>> = Mutex::new(None);

fn toggle_fullscreen(h: HWND) {
    unsafe {
        let back = RESTORE.lock().unwrap().take();
        if let Some(p) = back {
            SetWindowLongPtrW(h, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
            _ = SetWindowPlacement(h, &p);
            _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        } else {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut p).is_err() || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() { return; }
            *RESTORE.lock().unwrap() = Some(p);
            let r = mi.rcMonitor;
            SetWindowLongPtrW(h, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
            _ = SetWindowPos(h, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED);
        }
    }
}

fn is_fullscreen() -> bool { RESTORE.lock().unwrap().is_some() }

extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => SIZE.store((l.0 as u64 & 0xffff) << 32 | (l.0 as u64 >> 16 & 0xffff), Relaxed),
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDBLCLK => toggle_fullscreen(h),
            WM_KEYDOWN if l.0 & (1 << 30) != 0 => {} // 누르고 있을 때의 반복 입력
            WM_KEYDOWN if w.0 == VK_F11.0 as usize || (w.0 == VK_ESCAPE.0 as usize && is_fullscreen()) => toggle_fullscreen(h),
            WM_SETCURSOR if is_fullscreen() => { SetCursor(None); return LRESULT(1); }
            WM_DPICHANGED => {
                let r = &*(l.0 as *const RECT);
                _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_TIMER => tick(),
            // 그리기 스레드가 장치를 반납한 다음 창을 없앤다.
            WM_CLOSE => { STOP.store(true, Relaxed); _ = ShowWindow(h, SW_HIDE); }
            WM_FINISHED => { *RESTORE.lock().unwrap() = None; _ = DestroyWindow(h); }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(h, msg, w, l),
        }
        LRESULT(0)
    }
}

#[derive(Default)]
struct Minute { n: u32, frames: u64, lost: u64, skipped: u64, lat_sum: f64, lat_max: f64, seen: (u64, u64) }
static MINUTE: Mutex<Option<(Instant, Minute)>> = Mutex::new(None);

/// 1초마다 화면에 보일 값을 갱신하고, 빠진 프레임은 바로, 요약은 1분마다 남긴다.
fn tick() {
    let mut g = MINUTE.lock().unwrap();
    let (last, m) = g.get_or_insert_with(|| (Instant::now(), Minute::default()));
    let secs = last.elapsed().as_secs_f64().max(0.001);
    *last = Instant::now();
    let (n, sum, max) = (FRAMES.swap(0, Relaxed), LAT_SUM_US.swap(0, Relaxed) as f64 / 1e3, LAT_MAX_US.swap(0, Relaxed) as f64 / 1e3);
    let (lost, skipped) = (LOST.load(Relaxed), SKIPPED.load(Relaxed));
    let (dl, ds) = (lost - m.seen.0, skipped - m.seen.1);
    m.seen = (lost, skipped);
    let lat = if n > 0 { sum / n as f64 } else { 0.0 };
    *RECENT.lock().unwrap() = (n as f64 / secs, lat);
    if dl + ds > 0 { log::line("영상끊김", &format!("lost={dl} skipped={ds} fps={:.1} latency_ms={lat:.1} latency_max_ms={max:.1}", n as f64 / secs)); }
    m.n += 1; m.frames += n; m.lost += dl; m.skipped += ds; m.lat_sum += sum; m.lat_max = m.lat_max.max(max);
    if m.n >= 60 {
        if m.frames > 0 { log::line("영상요약", &format!("mode={} frames={} lost={} skipped={} latency_ms={:.1} latency_max_ms={:.1}", name(*MODE.lock().unwrap()), m.frames, m.lost, m.skipped, m.lat_sum / m.frames as f64, m.lat_max)); }
        *m = Minute { seen: m.seen, ..Default::default() };
    }
}

// ---------------------------------------------------------------- 수신

pub(crate) fn qpc_100ns() -> i64 {
    let (mut t, mut f) = (0, 0);
    unsafe { _ = QueryPerformanceCounter(&mut t); _ = QueryPerformanceFrequency(&mut f); }
    (t as i128 * 10_000_000 / f.max(1) as i128) as i64
}

struct Frame { sample: IMFSample, time: i64 }
// 그리기 스레드도 같은 MTA에 있다.
unsafe impl Send for Frame {}

#[implement(IMFSourceReaderCallback)]
struct Callback(mpsc::Sender<Result<Option<Frame>>>);

impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(&self, hr: HRESULT, _: u32, flags: u32, time: i64, sample: Ref<IMFSample>) -> Result<()> {
        let bad = (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32;
        _ = self.0.send(if hr.is_err() { Err(hr.into()) } else if flags & bad != 0 { Err(Error::new(E_FAIL, tr(["캡처보드 영상이 끊겼습니다", "The video stream stopped", "映像が途切れました", "视频流已中断"]))) }
            else { Ok(sample.as_ref().map(|s| Frame { sample: s.clone(), time })) });
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> Result<()> { Ok(()) }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> Result<()> { Ok(()) }
}

/// 쓰고 나면 반드시 Shutdown을 불러야 하는 장치
struct Source(IMFMediaSource);
impl Drop for Source { fn drop(&mut self) { unsafe { _ = self.0.Shutdown(); } } }

/// (이름, 장치) 목록
fn sources() -> Result<Vec<(String, IMFActivate)>> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 1)?;
        let a = a.unwrap();
        a.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut n) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&a, &mut list, &mut n)?;
        let all: Vec<IMFActivate> = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as _));
        all.into_iter().map(|d| {
            let (mut s, mut len) = (PWSTR::null(), 0);
            d.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut s, &mut len)?;
            let name = s.to_string().unwrap_or_default();
            CoTaskMemFree(Some(s.0 as _));
            Ok((name, d))
        }).collect()
    }
}

fn source(part: &str) -> Result<Source> {
    let mut all = sources()?;
    let i = crate::best(all.iter().map(|x| x.0.as_str()), part).ok_or_else(|| Error::new(E_FAIL, format!("{}: {part}", tr(["영상 장치를 찾을 수 없습니다", "Video device not found", "映像デバイスが見つかりません", "找不到视频设备"]))))?;
    unsafe { Ok(Source(all.swap_remove(i).1.ActivateObject()?)) }
}

pub fn device_names() -> Result<Vec<String>> {
    thread::spawn(|| with_mf(|| Ok(sources()?.into_iter().map(|x| x.0).collect()))).join().unwrap()
}

fn name((m, hdr): (Mode, bool)) -> String { format!("{m}{}", if hdr { " HDR" } else { "" }) }

fn types(r: &IMFSourceReader) -> Vec<((Mode, bool), IMFMediaType)> {
    unsafe {
        (0..).map_while(|i| r.GetNativeMediaType(STREAM, i).ok()).filter_map(|t| {
            let sub = t.GetGUID(&MF_MT_SUBTYPE).ok()?;
            if sub != MFVideoFormat_NV12 && sub != MFVideoFormat_P010 { return None; }
            let (s, f) = (t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?, t.GetUINT64(&MF_MT_FRAME_RATE).ok()?);
            let fps = ((f >> 32) as f64 / (f as u32).max(1) as f64).round() as u32;
            Some(((Mode { w: (s >> 32) as u32, h: s as u32, fps }, sub == MFVideoFormat_P010), t))
        }).collect()
    }
}

pub(crate) fn with_mf<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    unsafe {
        _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let r = f();
        _ = MFShutdown();
        r
    }
}

/// 목록에 보일 모드. 느리거나 작은 것은 빼고, 그런 것밖에 없는 장치는 모두 보여 준다.
fn choices(all: Vec<(Mode, bool)>) -> Vec<(Mode, bool)> {
    let mut v: Vec<_> = all.iter().copied().filter(|(m, _)| m.h >= 720 && m.fps >= 50 || m.h >= 2160 && m.fps >= 30).collect();
    if v.is_empty() { v = all; }
    v.sort_by_key(|(m, hdr)| std::cmp::Reverse((*hdr, m.h, m.w, m.fps)));
    v.dedup();
    v
}

fn remember(part: &str, types: &[((Mode, bool), IMFMediaType)]) -> Result<()> {
    if types.is_empty() { return Err(Error::new(E_FAIL, tr(["이 장치는 앱이 지원하는 영상 형식(NV12, P010)이 없습니다", "This device has no supported video format (NV12, P010)", "このデバイスには対応する映像形式(NV12、P010)がありません", "该设备没有受支持的视频格式（NV12、P010）"]))); }
    let d = DEVICE.lock().unwrap(); // 읽는 동안 다른 장치로 바뀌었으면 버린다
    if *d == part { *MODES.lock().unwrap() = choices(types.iter().map(|x| x.0).collect()); }
    Ok(())
}

/// 지금까지 알아낸 모드
pub fn modes(hdr: bool) -> Vec<Mode> { MODES.lock().unwrap().iter().filter(|x| x.1 == hdr).map(|x| x.0).collect() }

/// 목록에 없는 모드를 고른 경우 대신 쓸 것. 같은 해상도에서 가장 가까운 프레임, 없으면 그보다 작은 해상도
pub fn nearest(modes: &[Mode], want: Mode) -> Option<Mode> {
    modes.iter().filter(|m| (m.w, m.h) == (want.w, want.h)).min_by_key(|m| m.fps.abs_diff(want.fps)).or(modes.iter().find(|m| m.h <= want.h)).or(modes.first()).copied()
}

/// 모드를 아직 모르면 뒤에서 읽기 시작한다.
pub fn load_modes() {
    // 영상 창이 열려 있으면 연결할 때 채워진다. 장치를 두 번 열지 않는다.
    if MODES.lock().unwrap().is_empty() && !is_open() && !LOADING.swap(true, Relaxed) {
        thread::spawn(|| {
            let part = DEVICE.lock().unwrap().clone();
            let r = with_mf(|| {
                let s = source(&part)?;
                remember(&part, &types(&unsafe { MFCreateSourceReaderFromMediaSource(&s.0, None)? }))
            });
            match r {
                Ok(()) => if !is_open() { ERROR.lock().unwrap().clear(); },
                Err(e) => { if !is_open() && *DEVICE.lock().unwrap() == part { report(&e); } thread::sleep(Duration::from_secs(1)); }
            }
            LOADING.store(false, Relaxed);
            if *DEVICE.lock().unwrap() != part { load_modes(); } // 읽는 동안 장치가 바뀌었다
        });
    }
}

fn describe(e: &Error) -> String {
    match e.code() {
        E_FAIL => e.message(),
        MF_E_HW_MFT_FAILED_START_STREAMING => tr(["다른 프로그램이 캡처보드 영상을 쓰고 있습니다", "Another program is using the video device", "別のプログラムが映像デバイスを使用しています", "其他程序正在使用该视频设备"]).into(),
        E_ACCESSDENIED => tr(["캡처보드 영상을 열 수 없습니다. 다른 프로그램이 쓰고 있거나 Windows 카메라 권한이 꺼져 있습니다", "Cannot open the video device. Another program is using it, or Windows camera access is turned off", "映像デバイスを開けません。別のプログラムが使用中か、Windowsのカメラへのアクセスがオフになっています", "无法打开视频设备。其他程序正在使用，或 Windows 的相机访问权限已关闭"]).into(),
        _ => e.to_string(),
    }
}

fn report(e: &Error) {
    let text = describe(e);
    let mut cur = ERROR.lock().unwrap();
    if *cur != text { log::line("영상오류", &text); *cur = text; }
}

fn render_thread(h: isize) {
    unsafe {
        _ = AvSetMmThreadCharacteristicsW(w!("Playback"), &mut 0);
        // 게임 패드만 쓰는 동안 화면이 꺼지지 않게 한다. 스레드가 끝나면 풀린다.
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
    }
    let r = with_mf(|| {
        let mut gpu = None;
        while !STOP.load(Relaxed) {
            let r = session(HWND(h as *mut c_void), &mut gpu);
            LIVE.store(false, Relaxed);
            if let Err(e) = r {
                gpu = None;
                report(&e);
                for _ in 0..10 { if !STOP.load(Relaxed) { thread::sleep(Duration::from_millis(100)); } }
            }
        }
        ERROR.lock().unwrap().clear();
        Ok(())
    });
    if let Err(e) = r { report(&e); }
    log::line("영상", "닫힘");
    unsafe { _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_FINISHED, WPARAM(0), LPARAM(0)); }
}

fn session(h: HWND, slot: &mut Option<Gpu>) -> Result<()> {
    unsafe {
        RESTART.store(false, Relaxed); // 아래에서 최신 모드를 읽으므로 앞선 요청은 필요 없다
        let mode = *MODE.lock().unwrap();
        let part = DEVICE.lock().unwrap().clone();
        let src = source(&part)?;
        let (tx, rx) = mpsc::channel();
        let cb: IMFSourceReaderCallback = Callback(tx).into();
        let mut a = None;
        MFCreateAttributes(&mut a, 3)?;
        let a = a.unwrap();
        a.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &cb)?;
        a.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        a.SetUINT32(&MF_LOW_LATENCY, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&src.0, &a)?;
        let types = types(&reader);
        remember(&part, &types)?;
        let (_, ty) = types.into_iter().find(|t| t.0 == mode).ok_or_else(|| Error::new(E_FAIL, format!("{}: {}", tr(["지원하지 않는 화면 모드입니다", "Unsupported video mode", "対応していない映像モードです", "不支持的视频模式"]), name(mode))))?;
        reader.SetCurrentMediaType(STREAM, None, &ty)?;
        if slot.is_none() { *slot = Some(Gpu::new(h)?); }
        let gpu = slot.as_mut().unwrap();
        let request = || reader.ReadSample(STREAM, 0, None, None, None, None);
        for _ in 0..3 { request()?; }

        let period = 1e7 / mode.0.fps as f64;
        let (mut last, mut prev, mut shown) = (Instant::now(), 0i64, 0u64);
        let mut rec: Option<Recorder> = None;
        while !STOP.load(Relaxed) && !RESTART.swap(false, Relaxed) {
            // 프레임 없이 신호만 계속 오는 경우도 있으므로 매번 확인한다.
            if last.elapsed().as_secs() >= 5 { return Err(Error::new(E_FAIL, tr(["캡처보드에서 영상이 들어오지 않습니다", "No video is coming from the device", "デバイスから映像が届きません", "设备没有传来画面"]))); }
            let Ok(m) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
            let mut frame = m?;
            request()?;
            if let Some(f) = &frame { gap(&mut prev, f.time, period, shown); }
            // 밀린 프레임이 있으면 가장 새 것만 그린다. 지연이 쌓이지 않는다.
            while let Ok(m) = rx.try_recv() {
                let m = m?;
                request()?;
                if let Some(f) = m { if frame.is_some() { SKIPPED.fetch_add(1, Relaxed); } gap(&mut prev, f.time, period, shown); frame = Some(f); }
            }
            let Some(f) = frame else { continue };
            last = Instant::now();
            if record::wanted() != rec.is_some() {
                rec = None;
                if record::wanted() { match Recorder::new(&gpu.dev, mode.0, record::dir) { Ok(r) => rec = Some(r), Err(e) => record::fail(&e) } }
            }
            let visible = SIZE.load(Relaxed);
            let visible = visible >> 32 != 0 && visible as u32 != 0; // 최소화하면 0
            if visible || rec.is_some() { gpu.load(&f.sample, mode)?; }
            if visible { gpu.show(mode.0)?; }
            shown += 1;
            FRAMES.fetch_add(1, Relaxed);
            let stamp = f.sample.GetUINT64(&MFSampleExtension_DeviceTimestamp);
            let time = stamp.as_ref().map_or_else(|_| qpc_100ns(), |t| *t as i64);
            if let Ok(t) = stamp {
                let us = ((qpc_100ns() - t as i64) / 10).max(0) as u64;
                LAT_SUM_US.fetch_add(us, Relaxed);
                LAT_MAX_US.fetch_max(us, Relaxed);
            }
            // 화면에 먼저 보낸 다음 녹화한다. 녹화에 실패해도 재생은 계속한다.
            if let Some(Err(e)) = rec.as_ref().map(|r| gpu.record(r, mode.0, time)) {
                gpu.dev.GetDeviceRemovedReason()?; // 그래픽 장치가 초기화됐으면 다시 연결한다
                record::fail(&e);
                rec = None;
            }
            if shown == 1 {
                log::line("영상", &format!("연결 {}", name(mode)));
                ERROR.lock().unwrap().clear();
                LIVE.store(true, Relaxed);
            }
        }
        Ok(())
    }
}

/// 프레임 시각 간격으로 보드에서 빠진 수를 센다. 시작 직후 30장은 간격이 고르지 않아 뺀다.
fn gap(prev: &mut i64, time: i64, period: f64, shown: u64) {
    if *prev != 0 && shown > 30 { LOST.fetch_add(missing(time - *prev, period), Relaxed); }
    *prev = time;
}

fn missing(delta: i64, period: f64) -> u64 { ((delta as f64 / period).round() as i64 - 1).max(0) as u64 }

// ---------------------------------------------------------------- 그리기

// ponytail: 축소는 단순 선형 보간이다. 작은 창에서 계단 현상이 거슬리면 밉맵이나 Lanczos로 바꾼다.
const SHADER: &str = "
struct O { float4 p : SV_Position; float2 t : TEXCOORD; };
O vs(uint i : SV_VertexID) { O o; o.t = float2((i << 1) & 2, i & 2); o.p = float4(o.t * float2(2, -2) + float2(-1, 1), 0, 1); return o; }
Texture2D Y : register(t0); Texture2D C : register(t1); SamplerState S : register(s0);
cbuffer K : register(b0) { float scale; float hdr; float gain; float pad; }
static const float3x3 TO709 = { 1.6605, -0.5876, -0.0728, -0.1246, 1.1329, -0.0083, -0.0182, -0.1006, 1.1187 };
float3 pixel(float2 t) { // 제한 범위 YCbCr
    float y = (Y.Sample(S, t).r * scale - 16) / 219;
    float2 c = (C.Sample(S, t).rg * scale - 128) / 224;
    float3 v;
    if (hdr > 0) { // BT.2020, PQ. 1000nit를 1로 둔 선형 값으로 바꾼다
        float3 p = pow(saturate(float3(y + 1.4746 * c.y, y - 0.16455 * c.x - 0.57135 * c.y, y + 1.8814 * c.x)), 1 / 78.84375);
        v = saturate(mul(TO709, 10 * pow(max(p - 0.8359375, 0) / (18.8515625 - 18.6875 * p), 1 / 0.1593017578125)));
    } else { // BT.709
        v = saturate(float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x));
        v = v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4);
    }
    v = gain * v / (1 + (gain - 1) * v); // 어두운 곳은 gain배, 가장 밝은 곳은 그대로
    return v <= 0.0031308 ? v * 12.92 : 1.055 * pow(v, 1 / 2.4) - 0.055;
}
float4 ps(O i) : SV_Target { return float4(pixel(i.t), 1); }
// 녹화용 NV12(BT.709)의 밝기와 색상
static const float3 LUMA = { 0.2126, 0.7152, 0.0722 };
float4 py(O i) : SV_Target { return (dot(pixel(i.t), LUMA) * 219 + 16) / 255; }
float4 pc(O i) : SV_Target { float3 v = pixel(i.t); float y = dot(v, LUMA); return float4(((v.b - y) / 1.8556 * 224 + 128) / 255, ((v.r - y) / 1.5748 * 224 + 128) / 255, 0, 1); }";
/// HDR 영상을 일반 화면에 맞추는 기본 배율. 200nit 안팎의 글자가 흰색에 가깝게 보인다.
const HDR_GAIN: f32 = 12.0;

struct Texture { tex: ID3D11Texture2D, planes: [Option<ID3D11ShaderResourceView>; 2], mode: (u32, u32, bool) }
struct Gpu { dev: ID3D11Device, ctx: ID3D11DeviceContext, shaders: [Option<ID3D11PixelShader>; 3], params: ID3D11Buffer, swap: IDXGISwapChain1, rtv: Option<ID3D11RenderTargetView>, size: u64, tex: Option<Texture> }

impl Drop for Gpu {
    // 같은 창에 표시 버퍼를 다시 만들 수 있도록 바로 정리한다.
    fn drop(&mut self) { self.rtv = None; unsafe { self.ctx.ClearState(); self.ctx.Flush(); } }
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let mut b = None;
        D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut b, None)?;
        let b = b.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

impl Gpu {
    fn new(h: HWND) -> Result<Self> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            // 녹화에는 VIDEO_SUPPORT가 필요하다. 지원하지 않는 그래픽 카드에서도 재생은 되게 한다.
            let mut create = |flags| D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx));
            create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).or_else(|_| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            let dxgi: IDXGIDevice1 = dev.cast()?;
            dxgi.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 3, SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD, ..Default::default()
            };
            let swap = factory.CreateSwapChainForHwnd(&dev, h, &desc, None, None)?;
            factory.MakeWindowAssociation(h, DXGI_MWA_NO_ALT_ENTER)?;

            let (mut vs, mut shaders, mut sampler) = (None, [None, None, None], None);
            dev.CreateVertexShader(&compile(s!("vs"), s!("vs_4_0"))?, None, Some(&mut vs))?;
            for (p, name) in shaders.iter_mut().zip([s!("ps"), s!("py"), s!("pc")]) { dev.CreatePixelShader(&compile(name, s!("ps_4_0"))?, None, Some(p))?; }
            dev.CreateSamplerState(&D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default() }, Some(&mut sampler))?;
            let mut params = None;
            dev.CreateBuffer(&D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() }, None, Some(&mut params))?;
            ctx.PSSetConstantBuffers(0, Some(&[params.clone()]));
            ctx.VSSetShader(vs.as_ref(), None);
            ctx.PSSetSamplers(0, Some(&[sampler]));
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            Ok(Self { dev, ctx, shaders, params: params.unwrap(), swap, rtv: None, size: 0, tex: None })
        }
    }

    fn texture(&mut self, w: u32, h: u32, hdr: bool) -> Result<()> {
        if self.tex.as_ref().is_some_and(|t| t.mode == (w, h, hdr)) { return Ok(()); }
        let [whole, luma, chroma] = if hdr { [DXGI_FORMAT_P010, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM] } else { [DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM] };
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: whole, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DYNAMIC, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, MiscFlags: 0 };
            let mut tex = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            let view = |f| {
                let d = D3D11_SHADER_RESOURCE_VIEW_DESC { Format: f, ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } } };
                let mut v = None;
                self.dev.CreateShaderResourceView(&tex, Some(&d), Some(&mut v)).map(|_| v)
            };
            let planes = [view(luma)?, view(chroma)?];
            self.tex = Some(Texture { tex, planes, mode: (w, h, hdr) });
            Ok(())
        }
    }

    /// w는 한 줄의 바이트 수, h는 밝기 줄 수
    fn upload(&self, sample: &IMFSample, w: usize, h: usize) -> Result<()> {
        unsafe {
            let buf: IMF2DBuffer2 = sample.GetBufferByIndex(0)?.cast()?;
            let (mut p, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            buf.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut p, &mut pitch, &mut start, &mut len)?;
            let copy = || {
                // 세로로 뒤집힌 버퍼나 크기가 모자란 버퍼는 읽지 않는다.
                if pitch < w as i32 || (pitch as usize * (h + h / 2 - 1) + w) > len as usize - (p as usize - start as usize) {
                    return Err(Error::new(E_FAIL, tr(["영상 버퍼 크기가 맞지 않습니다", "Unexpected video buffer size", "映像バッファのサイズが一致しません", "视频缓冲区大小不符"])));
                }
                let t = &self.tex.as_ref().unwrap().tex;
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx.Map(t, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
                // 밝기 h줄 뒤에 색상 h/2줄이 이어진다.
                for y in 0..h + h / 2 {
                    std::ptr::copy_nonoverlapping(p.add(y * pitch as usize), (m.pData as *mut u8).add(y * m.RowPitch as usize), w);
                }
                self.ctx.Unmap(t, 0);
                Ok(())
            };
            let r = copy();
            _ = buf.Unlock2D();
            r
        }
    }

    /// 프레임을 GPU로 보낸다.
    fn load(&mut self, sample: &IMFSample, (m, hdr): (Mode, bool)) -> Result<()> {
        self.texture(m.w, m.h, hdr)?;
        self.upload(sample, m.w as usize * if hdr { 2 } else { 1 }, m.h as usize)?;
        let bright = f32::from_bits(BRIGHT.load(Relaxed));
        // P010은 16비트의 위쪽 10비트를 쓴다. 두 형식 모두 8비트 눈금(0~255)으로 맞춘다.
        let k: [f32; 4] = if hdr { [65535.0 / 256.0, 1.0, bright * HDR_GAIN, 0.0] } else { [255.0, 0.0, bright, 0.0] };
        unsafe { self.ctx.UpdateSubresource(&self.params, 0, None, k.as_ptr() as _, 0, 0); }
        Ok(())
    }

    /// 불러온 프레임을 rtv의 (x, y, w, h) 자리에 그린다.
    fn paint(&self, rtv: &ID3D11RenderTargetView, shader: usize, [x, y, w, h]: [f32; 4]) {
        unsafe {
            self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
            self.ctx.PSSetShader(self.shaders[shader].as_ref(), None);
            self.ctx.PSSetShaderResources(0, Some(&self.tex.as_ref().unwrap().planes));
            self.ctx.Draw(3, 0);
        }
    }

    /// 화면과 같은 색으로 원래 해상도의 NV12를 만들어 녹화 스레드에 보낸다.
    fn record(&self, r: &Recorder, m: Mode, time: i64) -> Result<()> {
        let Some((sample, tex, slice)) = r.frame()? else { return Ok(()) };
        for (shader, format, k) in [(1, DXGI_FORMAT_R8_UNORM, 1), (2, DXGI_FORMAT_R8G8_UNORM, 2)] {
            let d = D3D11_RENDER_TARGET_VIEW_DESC { Format: format, ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_RTV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 } } };
            let mut rtv = None;
            unsafe { self.dev.CreateRenderTargetView(&tex, Some(&d), Some(&mut rtv))?; }
            self.paint(rtv.as_ref().unwrap(), shader, [0.0, 0.0, (m.w / k) as f32, (m.h / k) as f32]);
        }
        unsafe { self.ctx.OMSetRenderTargets(None, None); }
        r.send(sample, time);
        Ok(())
    }

    fn show(&mut self, m: Mode) -> Result<()> {
        unsafe {
            let size = SIZE.load(Relaxed);
            let (ww, wh) = ((size >> 32) as u32, size as u32);
            if ww == 0 || wh == 0 { return Ok(()); } // 방금 최소화됐다
            if size != self.size || self.rtv.is_none() {
                self.ctx.OMSetRenderTargets(None, None);
                self.rtv = None;
                self.swap.ResizeBuffers(0, ww, wh, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                self.dev.CreateRenderTargetView(&back, None, Some(&mut self.rtv))?;
                self.size = size;
            }
            let k = (ww as f32 / m.w as f32).min(wh as f32 / m.h as f32);
            let (vw, vh) = (m.w as f32 * k, m.h as f32 * k);
            let rtv = self.rtv.as_ref().unwrap();
            self.ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0]);
            self.paint(rtv, 0, [(ww as f32 - vw) / 2.0, (wh as f32 - vh) / 2.0, vw, vh]);
            // 0: 모니터 주기를 기다리지 않고 넘긴다. 화면 찢어짐은 Windows가 막는다.
            self.swap.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_text_round_trip() {
        let m = Mode { w: 2560, h: 1440, fps: 60 };
        assert_eq!(Mode::parse(&m.to_string()), Some(m));
        for bad in ["", "0x0 0fps", "2560x1440", "ax1440 60fps", "2560x1440 60"] { assert_eq!(Mode::parse(bad), None); }
    }

    #[test]
    fn picks_a_supported_mode() {
        let m = |w, h, fps| Mode { w, h, fps };
        let list = [m(3840, 2160, 30), m(2560, 1440, 60), m(1920, 1080, 120), m(1920, 1080, 60)];
        assert_eq!(nearest(&list, m(2560, 1440, 144)), Some(m(2560, 1440, 60)));
        assert_eq!(nearest(&list, m(3440, 1440, 120)), Some(m(2560, 1440, 60)));
        assert_eq!(nearest(&list, m(1280, 720, 60)), Some(m(3840, 2160, 30)));
        assert_eq!(nearest(&[], m(1280, 720, 60)), None);
    }

    #[test]
    fn hides_slow_modes_unless_nothing_else() {
        let m = |h, fps| (Mode { w: h * 16 / 9, h, fps }, false);
        assert_eq!(choices(vec![m(1080, 30), m(1080, 60), m(2160, 30), m(1080, 60)]), [m(2160, 30), m(1080, 60)]);
        assert_eq!(choices(vec![m(480, 30), m(1080, 30)]), [m(1080, 30), m(480, 30)]);
    }

    #[test]
    fn counts_missing_frames() {
        let p = 1e7 / 60.0;
        assert_eq!([0.0, 1.0, 1.3, 2.0, 4.1].map(|k| missing((p * k) as i64, p)), [0, 0, 0, 1, 3]);
    }

    #[test]
    fn shader_compiles() {
        compile(s!("vs"), s!("vs_4_0")).unwrap();
        for p in [s!("ps"), s!("py"), s!("pc")] { compile(p, s!("ps_4_0")).unwrap(); }
    }

    /// 실제 그래픽 카드로 20초를 녹화한다: cargo test --release -- --ignored records
    /// 캡처보드처럼 프레임 간격을 고르지 않게 하고 가끔 빠뜨린다.
    /// 1초마다 흰 화면(0.1초)과 1kHz 소리를 같은 시각에 넣는다. 저장 위치는 THUNDERCAP_TEST 환경 변수
    #[test]
    #[ignore]
    fn records_flash_and_beep() {
        with_mf(|| unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_OVERLAPPEDWINDOW, 0, 0, 640, 360, None, None, None, None)?;
            let (mut gpu, m) = (Gpu::new(h)?, Mode::parse(&std::env::var("THUNDERCAP_MODE").unwrap_or("1920x1080 60fps".into())).unwrap());
            let rec = Recorder::new(&gpu.dev, m, || std::env::var_os("THUNDERCAP_TEST").expect("THUNDERCAP_TEST").into())?;
            thread::sleep(Duration::from_secs(1));
            let t0 = qpc_100ns();
            let sound = thread::spawn(move || for i in 0..4000i64 {
                let at = t0 + i * 50_000;
                while qpc_100ns() < at + 50_000 { thread::sleep(Duration::from_millis(1)); }
                let p: Vec<[f32; 2]> = (0..240).map(|k| i * 240 + k).map(|n| if n % 48000 < 4800 { [(n as f32 * std::f32::consts::TAU / 48.0).sin() * 0.5; 2] } else { [0.0; 2] }).collect();
                record::audio(&p, 48000, at);
            });
            let step = 10_320_000 / m.fps as i64 - 179; // 58fps 신호를 60fps로 받을 때와 같은 비율
            for i in (0..20 * m.fps as i64 - 40).filter(|i| i % 50 != 49) {
                let since = i * step + i % 3 * 5_000;
                let at = t0 + since;
                while qpc_100ns() < at { thread::sleep(Duration::from_millis(1)); }
                let b = MFCreate2DMediaBuffer(m.w, m.h, u32::from_le_bytes(*b"NV12"), false)?;
                let (mut p, mut pitch) = (std::ptr::null_mut(), 0);
                b.cast::<IMF2DBuffer>()?.Lock2D(&mut p, &mut pitch)?;
                // 왼쪽 절반은 BT.709 빨강, 오른쪽은 깜박임
                let (w, h, v) = (m.w as usize, m.h as usize, if since % 10_000_000 < 1_000_000 { 235u8 } else { 16 });
                for y in 0..h + h / 2 {
                    let row = std::slice::from_raw_parts_mut(p.add(y * pitch as usize), w);
                    if y < h { row[..w / 2].fill(63); row[w / 2..].fill(v); }
                    else { for (x, c) in row.iter_mut().enumerate() { *c = if x >= w / 2 { 128 } else if x % 2 == 0 { 102 } else { 240 }; } }
                }
                b.cast::<IMF2DBuffer>()?.Unlock2D()?;
                let s = MFCreateSample()?;
                s.AddBuffer(&b)?;
                gpu.load(&s, (m, false))?;
                gpu.record(&rec, m, at)?;
            }
            sound.join().unwrap();
            drop(rec);
            record::wait();
            assert_eq!(record::status().error, "");
            Ok(())
        }).unwrap();
    }
}
