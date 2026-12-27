//! 소리 엔진. 캡처보드 입력을 최소 지연으로 스피커에 내보낸다. 화면(콘솔, UI)은 상태만 읽는다.
use crate::{bridge::Bridge, lang::tr, log, record};
use std::{sync::{Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed}}, time::Duration};
use windows::{
    core::*,
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::*,
        Media::{Audio::{*, Endpoints::*}, KernelStreaming::WAVE_FORMAT_EXTENSIBLE, Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT}},
        System::{Com::*, Performance::*, Threading::*},
    },
};

pub const DEFAULT_INPUT: &str = "HDMI/Line In(Live Gamer";
/// 독점 모드 버퍼(100ns). 장치 최소값은 3ms지만 USB 스피커 한 종은 소리의 1/3이 빠졌고,
/// 캡처보드는 40초에 14-21번 불연속이 표시됐다. 5ms에서는 출력 누락이 없고 입력 불연속은 150초에 1번이었다.
const EXCLUSIVE_PERIOD: i64 = 50_000;
static RESTART: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static LATENCY_US: AtomicU64 = AtomicU64::new(0);
static UNDERRUNS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static MARGIN_US: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicBool = AtomicBool::new(false);
static PEAK: AtomicU64 = AtomicU64::new(0);
// 아래 네 개는 로그용이다. 1초마다 읽고 0으로 되돌린다(DISC는 누적).
static LOG_PEAK: AtomicU64 = AtomicU64::new(0);
static CAP_GAP_US: AtomicU64 = AtomicU64::new(0);
static REN_GAP_US: AtomicU64 = AtomicU64::new(0);
static DISC: AtomicU64 = AtomicU64::new(0);
/// 독점 출력에서 프로그램이 직접 적용하는 Windows 음량(f32 비트)
static WIN_GAIN: AtomicU32 = AtomicU32::new(0);
static VOLUME: Mutex<Option<SoftVolume>> = Mutex::new(None);

/// 하드웨어 음량 조절이 없는 장치는 독점 모드에서 Windows 음량과 음소거가 무시되어 최대 음량으로 나간다.
struct SoftVolume { ep: IAudioEndpointVolume, level: bool, mute: bool }
// 모든 스레드가 같은 MTA에 있다.
unsafe impl Send for SoftVolume {}

impl SoftVolume {
    fn new(d: &IMMDevice) -> Result<Self> {
        unsafe {
            let ep: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
            let hw = ep.QueryHardwareSupport()?;
            Ok(Self { ep, level: hw & ENDPOINT_HARDWARE_SUPPORT_VOLUME == 0, mute: hw & ENDPOINT_HARDWARE_SUPPORT_MUTE == 0 })
        }
    }
    fn gain(&self) -> Result<f32> {
        unsafe {
            if self.mute && self.ep.GetMute()?.as_bool() { return Ok(0.0); }
            Ok(if self.level { 10f32.powf(self.ep.GetMasterVolumeLevel()?.min(0.0) / 20.0) } else { 1.0 })
        }
    }
}

static SETTINGS: Mutex<Settings> = Mutex::new(Settings { input: String::new(), output: None, exclusive: false });
static INFO: Mutex<Info> = Mutex::new(Info { input: String::new(), output: String::new(), exclusive: false, error: String::new() });
/// 사용자가 정한 음량(f32 비트)
static USER_GAIN: AtomicU32 = AtomicU32::new(0);

/// output이 None이면 Windows 기본 출력을 따라간다.
#[derive(Clone, Default, PartialEq)]
pub struct Settings { pub input: String, pub output: Option<String>, pub exclusive: bool }

/// 연결된 장치와 마지막 오류. error가 비어 있으면 정상이다.
#[derive(Clone, Default, PartialEq)]
pub struct Info { pub input: String, pub output: String, pub exclusive: bool, pub error: String }

pub struct Stats { pub live: bool, pub latency_ms: f64, pub underruns: u64, pub late: u64, pub margin_ms: f64, pub peak: f32 }

pub fn info() -> Info { INFO.lock().unwrap().clone() }

/// peak는 지난 호출 이후의 최댓값이다.
pub fn stats() -> Stats {
    Stats { live: LIVE.load(Relaxed), latency_ms: LATENCY_US.load(Relaxed) as f64 / 1e3, underruns: UNDERRUNS.load(Relaxed),
        late: LATE.load(Relaxed), margin_ms: MARGIN_US.load(Relaxed) as f64 / 1e3, peak: PEAK.swap(0, Relaxed) as f32 / 1e6 }
}

/// 0.0-1.0. 재생을 끊지 않고 바로 적용된다.
pub fn set_gain(g: f32) { USER_GAIN.store(g.clamp(0.0, 1.0).to_bits(), Relaxed); }

/// 장치나 모드를 바꾼다. 다시 연결하는 동안 소리가 잠깐 끊긴다.
pub fn configure(s: Settings) {
    {
        let mut cur = SETTINGS.lock().unwrap();
        if *cur == s { return; }
        *cur = s.clone();
        RESTART.store(true, Relaxed);
    }
    log::line("설정", &describe(&s));
}

fn totals() -> String { format!("underrun={} late={} input_disc={}", UNDERRUNS.load(Relaxed), LATE.load(Relaxed), DISC.load(Relaxed)) }

fn describe(s: &Settings) -> String {
    format!("input={} output={} exclusive={}", s.input, s.output.as_deref().unwrap_or("기본"), s.exclusive)
}

pub fn start(s: Settings) {
    log::prune();
    log::line("시작", &format!("version={} {}", env!("CARGO_PKG_VERSION"), describe(&s)));
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| { log::line("비정상종료", &p.to_string()); old(p); }));
    *SETTINGS.lock().unwrap() = s;
    *THREAD.lock().unwrap() = Some(std::thread::spawn(audio_thread));
    std::thread::spawn(watch_thread);
}

/// 소리를 줄인 뒤 장치를 멈추고 반납한다. 장치가 응답하지 않아도 1.5초 안에 돌아온다.
pub fn stop() {
    STOP.store(true, Relaxed);
    if let Some(t) = THREAD.lock().unwrap().take() {
        for _ in 0..150 {
            if t.is_finished() { log::line("종료", &format!("정상, 전체 {}", totals())); return; }
            std::thread::sleep(Duration::from_millis(10));
        }
        log::line("종료", &format!("소리 스레드가 1.5초 안에 끝나지 않음, 전체 {}", totals()));
    }
}

/// (입력, 출력) 장치 이름. UI 스레드는 COM을 다른 방식으로 쓰므로 별도 스레드에서 읽는다.
pub fn device_names() -> Result<(Vec<String>, Vec<String>)> {
    std::thread::spawn(|| {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
        let list = |f| devices(f)?.iter().map(name).collect::<Result<Vec<_>>>();
        Ok((list(eCapture)?, list(eRender)?))
    }).join().unwrap()
}

struct Stream { client: IAudioClient, event: Owned<HANDLE>, rate: u32, ch: usize, float: bool, frames: u32, period: u32, exclusive: bool }

fn enumerator() -> Result<IMMDeviceEnumerator> { unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } }

fn name(d: &IMMDevice) -> Result<String> {
    unsafe { Ok(d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string()) }
}

fn devices(flow: EDataFlow) -> Result<Vec<IMMDevice>> {
    unsafe {
        let c = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..c.GetCount()?).map(|i| c.Item(i)).collect()
    }
}

fn find(flow: EDataFlow, part: &str) -> Result<IMMDevice> {
    let all: Vec<_> = devices(flow)?.into_iter().filter_map(|d| Some((name(&d).ok()?.to_lowercase(), d))).collect();
    let part_low = part.to_lowercase();
    if let Some(i) = crate::best(all.iter().map(|x| x.0.as_str()), &part_low) { return Ok(all[i].1.clone()); }
    Err(Error::new(E_FAIL, format!("{}: {part}", tr(["장치를 찾을 수 없습니다", "Device not found", "デバイスが見つかりません", "找不到设备"]))))
}

fn default_id() -> Result<String> {
    unsafe {
        let p = enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(s)
    }
}

impl Stream {
    /// exclusive: 독점 모드로 열 때의 최소 버퍼 길이(100ns)
    fn open(d: &IMMDevice, exclusive: Option<i64>) -> Result<Self> { match exclusive { Some(p) => Self::exclusive(d, p), None => Self::shared(d) } }

    fn finish(client: IAudioClient, f: &WAVEFORMATEX, float: bool, period: i64, exclusive: bool) -> Result<Self> {
        unsafe {
            let event = Owned::new(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(*event)?;
            Ok(Self { frames: client.GetBufferSize()?, client, event, rate: f.nSamplesPerSec, ch: f.nChannels as usize, float,
                period: ((period * f.nSamplesPerSec as i64 + 5_000_000) / 10_000_000) as u32, exclusive })
        }
    }

    fn shared(d: &IMMDevice) -> Result<Self> {
        unsafe {
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            let pf = client.GetMixFormat()?;
            let f = *pf;
            let tag = f.wFormatTag as u32;
            let float = tag == WAVE_FORMAT_IEEE_FLOAT
                || (tag == WAVE_FORMAT_EXTENSIBLE && { let g = (*(pf as *const WAVEFORMATEXTENSIBLE)).SubFormat; g == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT });
            let mut period = 0;
            client.GetDevicePeriod(Some(&mut period), None)?;
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, pf, None);
            CoTaskMemFree(Some(pf as _));
            r?;
            if !float { return Err(Error::new(E_FAIL, tr(["지원하지 않는 공유 형식입니다", "Unsupported shared-mode format", "対応していない共有モードの形式です", "不支持的共享模式格式"]))); }
            Self::finish(client, &f, true, period, false)
        }
    }

    fn exclusive(d: &IMMDevice, min: i64) -> Result<Self> {
        unsafe {
            let mut last = Error::new(E_FAIL, tr(["독점 모드 형식이 없습니다", "No exclusive-mode format available", "排他モードで使える形式がありません", "没有可用的独占模式格式"]));
            for rate in [48000u32, 44100] {
                let f = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 2, nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate * 4, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
                let mut client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
                if client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &f, None) != S_OK { continue; }
                let mut period = 0;
                client.GetDevicePeriod(None, Some(&mut period))?;
                period = period.max(min);
                let init = |c: &IAudioClient, p: i64| c.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, p, p, &f, None);
                let mut r = init(&client, period);
                if r.as_ref().is_err_and(|e| e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED) {
                    period = (client.GetBufferSize()? as i64 * 10_000_000 + rate as i64 / 2) / rate as i64;
                    client = d.Activate(CLSCTX_ALL, None)?;
                    r = init(&client, period);
                }
                match r {
                    Ok(()) => return Self::finish(client, &f, false, period, true),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }

    unsafe fn read(&self, p: *const u8, i: usize) -> [f32; 2] {
        let at = |c: usize| unsafe {
            let k = i * self.ch + c.min(self.ch - 1);
            if self.float { *(p as *const f32).add(k) } else { *(p as *const i16).add(k) as f32 / 32768.0 }
        };
        [at(0), at(1)]
    }

    unsafe fn write(&self, p: *mut u8, i: usize, s: [f32; 2]) {
        for c in 0..self.ch {
            let v = if self.ch == 1 { (s[0] + s[1]) * 0.5 } else if c < 2 { s[c] } else { 0.0 };
            let k = i * self.ch + c;
            unsafe {
                if self.float { *(p as *mut f32).add(k) = v } else { *(p as *mut i16).add(k) = (v * 32767.0).clamp(-32768.0, 32767.0) as i16 }
            }
        }
    }
}

/// QPC 시각(초)
fn now(freq: i64) -> f64 {
    let mut t = 0;
    unsafe { _ = QueryPerformanceCounter(&mut t); }
    t as f64 / freq as f64
}

fn session(o: &Settings) -> Result<()> {
    unsafe {
        let din = find(eCapture, &o.input)?;
        let dout = match &o.output { Some(n) => find(eRender, n)?, None => enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)? };
        // 다른 프로그램이 입력을 쓰고 있으면 공유 모드로 받는다.
        let cap = Stream::open(&din, Some(EXCLUSIVE_PERIOD)).or_else(|_| Stream::open(&din, None))?;
        let ren = if o.exclusive { Stream::open(&dout, Some(EXCLUSIVE_PERIOD)).or_else(|_| Stream::open(&dout, None))? } else { Stream::open(&dout, None)? };
        // 공유 출력은 Windows가 음량을 적용한다. 독점에서 음량을 읽지 못하면 소리를 내지 않는다.
        let vol = if ren.exclusive { Some(SoftVolume::new(&dout)?) } else { None };
        let g = vol.as_ref().map_or(Ok(1.0), |v| v.gain())?;
        {
            // 주 스레드가 이전 장치의 음량으로 덮어쓰지 않도록 잠근 채 같이 바꾼다.
            let mut v = VOLUME.lock().unwrap();
            *v = vol;
            WIN_GAIN.store(g.to_bits(), Relaxed);
        }
        let desc = |d: &IMMDevice, s: &Stream| Ok::<_, Error>(format!("{} ({} {:.0}ms, {}Hz)", name(d)?, if s.exclusive { tr(["독점", "exclusive", "排他", "独占"]) } else { tr(["공유", "shared", "共有", "共享"]) }, s.period as f64 * 1e3 / s.rate as f64, s.rate));
        let info = Info { input: desc(&din, &cap)?, output: desc(&dout, &ren)?, exclusive: ren.exclusive, error: String::new() };

        let cc: IAudioCaptureClient = cap.client.GetService()?;
        let rc: IAudioRenderClient = ren.client.GetService()?;
        let clock: IAudioClock = ren.client.GetService()?;
        let clock_freq = clock.GetFrequency()? as f64;
        let mut qf = 0;
        QueryPerformanceFrequency(&mut qf)?;

        let mut br = Bridge::new(cap.rate, ren.rate);
        let mut buf = vec![[0f32; 2]; ren.frames as usize];
        let first = if ren.exclusive { ren.frames } else { ren.period.min(ren.frames) };
        rc.GetBuffer(first)?;
        rc.ReleaseBuffer(first, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        let mut written = first as u64;
        let (mut heard, mut cap_end) = (now(qf), 0.0f64);
        let mut packet = Vec::new();
        let mut gain = 0f32; // 0에서 시작해 갑자기 큰 소리가 나지 않게 한다
        cap.client.Start()?;
        ren.client.Start()?;
        let mut last_ren = now(qf);

        let mut counted = 0;
        *INFO.lock().unwrap() = info;

        // 출력 이벤트를 먼저 확인한다.
        let events = [*ren.event, *cap.event];
        let mut closing = false;
        loop {
            // 바로 멈추면 "틱" 소리가 난다. 음량을 0으로 줄인 다음 끝낸다.
            closing |= RESTART.swap(false, Relaxed) || STOP.load(Relaxed);
            if closing && gain < 0.001 { break; }
            let w = WaitForMultipleObjects(&events, false, 1000);
            if w == WAIT_FAILED { return Err(Error::from_thread()); }
            // 어느 쪽이 깨웠든 도착한 입력부터 모두 가져온다.
            loop {
                let (mut p, mut n, mut fl, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                cc.GetBuffer(&mut p, &mut n, &mut fl, None, Some(&mut qpc))?;
                if n == 0 { break; }
                let silent = fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let mut peak = 0f32;
                packet.clear();
                for i in 0..n as usize {
                    let s = if silent { [0.0; 2] } else { cap.read(p, i) };
                    peak = peak.max(s[0].abs()).max(s[1].abs());
                    br.push(s);
                    packet.push(s);
                }
                cc.ReleaseBuffer(n)?;
                PEAK.fetch_max((peak * 1e6) as u64, Relaxed);
                LOG_PEAK.fetch_max((peak * 1e6) as u64, Relaxed);
                let t = now(qf);
                if cap_end > 0.0 {
                    CAP_GAP_US.fetch_max(((t - heard) * 1e6) as u64, Relaxed);
                    // 첫 묶음에는 원래 불연속 표시가 붙는다.
                    if fl & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 { DISC.fetch_add(1, Relaxed); }
                }
                heard = t;
                // usbaudio 독점 입력의 시각은 첫 샘플이 아니라 읽은 시각이었다(실측 차이 0.01ms).
                cap_end = qpc as f64 / 1e7 + if cap.exclusive { 0.0 } else { n as f64 / cap.rate as f64 };
                record::audio(&packet, cap.rate, ((cap_end - n as f64 / cap.rate as f64) * 1e7) as i64);
            }
            let t = now(qf);
            if w != WAIT_OBJECT_0 && t - last_ren > 3.0 { return Err(Error::new(E_FAIL, tr(["출력 장치가 응답하지 않습니다", "The output device is not responding", "出力デバイスが応答しません", "输出设备没有响应"]))); }
            if t - heard > 10.0 { return Err(Error::new(E_FAIL, tr(["캡처보드에서 소리가 들어오지 않습니다", "No audio is coming from the input device", "入力デバイスから音声が届きません", "输入设备没有传来声音"]))); }
            if w != WAIT_OBJECT_0 { continue; }
            if t - last_ren > 1.9 * ren.period as f64 / ren.rate as f64 { LATE.fetch_add(1, Relaxed); }
            REN_GAP_US.fetch_max(((t - last_ren) * 1e6) as u64, Relaxed);
            last_ren = t;
            let live = cap_end > 0.0 && t - heard < 0.1;
            let n = if ren.exclusive { ren.frames } else { ren.period.min(ren.frames).saturating_sub(ren.client.GetCurrentPadding()?) };
            if n == 0 { continue; }
            let out = &mut buf[..n as usize];
            br.pull(out, live);
            let p = rc.GetBuffer(n)?;
            let goal = if closing { 0.0 } else { 1.0 } * f32::from_bits(USER_GAIN.load(Relaxed)) * f32::from_bits(WIN_GAIN.load(Relaxed));
            for (i, s) in out.iter().enumerate() {
                gain += (goal - gain) * 0.002;
                ren.write(p, i, [s[0] * gain, s[1] * gain]);
            }
            rc.ReleaseBuffer(n, 0)?;
            written += n as u64;

            // 방금 쓴 마지막 샘플이 보드에 들어온 시각과 스피커로 나갈 시각의 차이
            let (mut pos, mut qpc) = (0u64, 0u64);
            clock.GetPosition(&mut pos, Some(&mut qpc))?;
            let plays = qpc as f64 / 1e7 + written as f64 / ren.rate as f64 - pos as f64 / clock_freq;
            LATENCY_US.store(((plays - (cap_end - br.queued())) * 1e6).max(0.0) as u64, Relaxed);
            UNDERRUNS.fetch_add(br.underruns - counted, Relaxed);
            counted = br.underruns;
            MARGIN_US.store((br.margin_ms() * 1e3) as u64, Relaxed);
            LIVE.store(live, Relaxed);
        }
        std::thread::sleep(Duration::from_millis(40)); // 이미 넘긴 소리가 다 나올 때까지
        for c in [&cap.client, &ren.client] { c.Stop()?; c.Reset()?; }
        Ok(())
    }
}

fn audio_thread() {
    unsafe {
        _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // 실패해도 일반 우선순위로 재생된다. 그때는 "늦은 처리"가 늘어난다.
        _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0);
    }
    while !STOP.load(Relaxed) {
        let s = SETTINGS.lock().unwrap().clone();
        let r = session(&s);
        LIVE.store(false, Relaxed);
        if let Err(e) = r {
            INFO.lock().unwrap().error = match e.code() {
                AUDCLNT_E_DEVICE_IN_USE => tr(["다른 프로그램이 장치를 독점하고 있습니다", "Another program has exclusive control of the device", "別のプログラムがデバイスを独占しています", "其他程序正在独占该设备"]).into(),
                AUDCLNT_E_DEVICE_INVALIDATED => tr(["장치 연결이 끊겼거나 설정이 바뀌었습니다", "The device was disconnected or its settings changed", "デバイスが切断されたか、設定が変更されました", "设备已断开或设置已更改"]).into(),
                E_FAIL => e.message(),
                _ => e.to_string(),
            };
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// 1초마다 불러 연결 변화와 끊김을 바로 남기고, 1분마다 요약을 남긴다.
#[derive(Default)]
struct Recorder { info: Info, under: u64, late: u64, disc: u64, live: bool, cpu: log::Cpu, n: u32, live_n: u32, lat: (f64, f64, f64), peak: f64, cpu_max: f64, sum: (u64, u64, u64) }

impl Recorder {
    fn tick(&mut self) {
        let i = info();
        if i != self.info {
            if i.error.is_empty() { log::line("연결", &format!("input={} output={}", i.input, i.output)); } else { log::line("오류", &i.error); }
            self.info = i;
        }
        let live = LIVE.load(Relaxed);
        if live != self.live { log::line("입력", if live { "들어옴" } else { "멈춤" }); self.live = live; }

        let (u, l, d) = (UNDERRUNS.load(Relaxed), LATE.load(Relaxed), DISC.load(Relaxed));
        let (du, dl, dd) = (u - self.under, l - self.late, d - self.disc);
        (self.under, self.late, self.disc) = (u, l, d);
        let (cap, ren) = (CAP_GAP_US.swap(0, Relaxed) as f64 / 1e3, REN_GAP_US.swap(0, Relaxed) as f64 / 1e3);
        let (lat, margin, cpu) = (LATENCY_US.load(Relaxed) as f64 / 1e3, MARGIN_US.load(Relaxed) as f64 / 1e3, self.cpu.percent());
        if du + dl + dd > 0 {
            log::line("끊김", &format!("underrun={du} late={dl} input_disc={dd} input_gap_ms={cap:.1} output_gap_ms={ren:.1} latency_ms={lat:.1} margin_ms={margin:.1} cpu={cpu:.0}"));
        }

        if self.n == 0 { self.lat = (f64::MAX, 0.0, 0.0); }
        self.n += 1;
        if live { self.live_n += 1; self.lat = (self.lat.0.min(lat), self.lat.1 + lat, self.lat.2.max(lat)); }
        self.peak = self.peak.max(LOG_PEAK.swap(0, Relaxed) as f64 / 1e6);
        self.cpu_max = self.cpu_max.max(cpu);
        self.sum = (self.sum.0 + du, self.sum.1 + dl, self.sum.2 + dd);
        if self.n >= 60 {
            if self.live_n > 0 {
                let (a, b, c) = self.lat;
                log::line("요약", &format!("live_s={} latency_ms={a:.1}/{:.1}/{c:.1} underrun={} late={} input_disc={} margin_ms={margin:.1} peak_db={:.0} volume={:.0} cpu_max={:.0}",
                    self.live_n, b / self.live_n as f64, self.sum.0, self.sum.1, self.sum.2, 20.0 * self.peak.max(1e-6).log10(), f32::from_bits(USER_GAIN.load(Relaxed)) * 100.0, self.cpu_max));
            }
            (self.n, self.live_n, self.peak, self.cpu_max, self.sum) = (0, 0, 0.0, 0.0, (0, 0, 0));
        }
    }
}

/// 독점 출력의 Windows 음량과 기본 출력 장치 변경을 살피고 로그를 남긴다.
fn watch_thread() {
    unsafe { _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    let mut id = default_id().unwrap_or_default();
    let mut rec = Recorder::default();
    rec.cpu.percent();
    loop {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(v) = &*VOLUME.lock().unwrap() && let Ok(g) = v.gain() { WIN_GAIN.store(g.to_bits(), Relaxed); }
        }
        rec.tick();
        if let Ok(n) = default_id() && n != id {
            id = n;
            if SETTINGS.lock().unwrap().output.is_none() { RESTART.store(true, Relaxed); }
        }
    }
}
