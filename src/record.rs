//! 녹화. 화면에 보이는 영상을 그래픽 카드로 압축해 MP4로 저장한다. 소리는 앱 음량을 적용하기 전의 입력이다.
//! 압축과 파일 쓰기는 녹화 스레드에서 하고, 재생하는 스레드는 기다리지 않는다.
use crate::{lang::tr, log, video::{Mode, with_mf}};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed}, mpsc::{self, Receiver, Sender}}, thread, time::{Duration, Instant}};
use windows::{
    Win32::{
        Graphics::Direct3D11::*,
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, SystemInformation::GetLocalTime},
        UI::Shell::{FOLDERID_Videos, KF_FLAG_CREATE, SHGetKnownFolderPath},
    },
    core::*,
};

/// 파일의 소리 주파수. 입력이 다르면 여기에 맞춘다.
const RATE: i64 = 48_000;
/// 압축을 기다리는 프레임 수의 한도. 넘으면 그 프레임은 녹화에서 빠진다.
const POOL: u32 = 12;

/// 사용자가 녹화를 켰는지. 영상이 다시 연결되면 새 파일로 이어서 녹화한다.
static WANT: AtomicBool = AtomicBool::new(false);
/// 끝나지 않은 녹화 스레드 수
static ACTIVE: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// 한 번에 하나만 녹화한다. 이전 파일을 마무리한 뒤 새 파일을 시작한다.
static ONE: Mutex<()> = Mutex::new(());
static LISTEN: AtomicBool = AtomicBool::new(false);
static AUDIO: Mutex<Option<Sender<Msg>>> = Mutex::new(None);
static STATUS: Mutex<Status> = Mutex::new(Status { since: None, bytes: 0, dropped: 0, saved: String::new(), error: String::new() });

/// since는 첫 프레임을 쓴 시각, saved는 마지막으로 저장한 파일 이름
#[derive(Clone)]
pub struct Status { pub since: Option<Instant>, pub bytes: u64, pub dropped: u64, pub saved: String, pub error: String }

pub fn status() -> Status { Status { dropped: DROPPED.load(Relaxed), ..STATUS.lock().unwrap().clone() } }
pub fn wanted() -> bool { WANT.load(Relaxed) }
pub fn set(on: bool) {
    if on { let mut s = STATUS.lock().unwrap(); s.error.clear(); s.saved.clear(); s.since = None; }
    WANT.store(on, Relaxed);
}

/// 녹화를 멈추고 이유를 화면과 로그에 남긴다.
pub fn fail(e: &Error) {
    WANT.store(false, Relaxed);
    log::line("녹화오류", &e.to_string());
    STATUS.lock().unwrap().error = format!("{}: {e}", tr(["녹화하지 못했습니다", "Recording failed", "録画できませんでした", "录制失败"]));
}

/// 파일을 마무리할 때까지 최대 20초 기다린다. 프로그램을 끝낼 때 쓴다.
pub fn wait() {
    for _ in 0..2000 {
        if ACTIVE.load(Relaxed) == 0 { return; }
        thread::sleep(Duration::from_millis(10));
    }
    log::line("녹화오류", "20초 안에 파일을 마무리하지 못함");
}

pub fn dir() -> PathBuf {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_CREATE, None).map(|p| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); s });
        PathBuf::from(p.unwrap_or_default()).join("ThunderCap")
    }
}

/// 날짜와 시각으로 된 이름. 이미 있는 파일은 덮어쓰지 않는다.
fn new_path(dir: &Path) -> PathBuf {
    let t = unsafe { GetLocalTime() };
    let name = format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    (1..).map(|i| dir.join(if i == 1 { format!("{name}.mp4") } else { format!("{name} ({i}).mp4") })).find(|p| !p.exists()).unwrap()
}

/// 소리 스레드가 부른다. time은 첫 샘플의 시각(100ns). 녹화 중이 아니면 바로 돌아가고, 잠금을 기다리지 않는다.
pub fn audio(packet: &[[f32; 2]], rate: u32, time: i64) {
    if LISTEN.load(Relaxed) && let Ok(g) = AUDIO.try_lock() && let Some(tx) = &*g { _ = tx.send(Msg::Audio(packet.to_vec(), rate, time)); }
}

enum Msg { Video(IMFSample, i64), Audio(Vec<[f32; 2]>, u32, i64) }
// 모든 스레드가 같은 MTA에 있다.
unsafe impl Send for Msg {}

/// 그리기 스레드가 가진다. 버리면 녹화 스레드가 파일을 마무리한다.
pub struct Recorder { tx: Sender<Msg>, frames: IMFVideoSampleAllocatorEx, ready: Arc<AtomicBool> }

impl Drop for Recorder {
    fn drop(&mut self) { LISTEN.store(false, Relaxed); *AUDIO.lock().unwrap() = None; }
}

struct Gpu(IMFDXGIDeviceManager, ID3D11Device);
unsafe impl Send for Gpu {}

impl Recorder {
    /// dir은 녹화 스레드에서 부른다. 느린 디스크나 네트워크 폴더가 화면을 멈추지 않게 한다.
    pub fn new(dev: &ID3D11Device, m: Mode, dir: fn() -> PathBuf) -> Result<Self> {
        unsafe {
            // 압축기가 다른 스레드에서 같은 장치를 쓴다.
            _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut man) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut man)?;
            let man = man.unwrap();
            man.ResetDevice(dev, token)?;

            let mut frames: Option<IMFVideoSampleAllocatorEx> = None;
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut frames as *mut _ as _)?;
            let frames = frames.unwrap();
            frames.SetDirectXManager(&man)?;
            let a = attributes(1)?;
            a.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
            frames.InitializeSampleAllocatorEx(4, POOL, &a, &video_type(&MFVideoFormat_NV12, m)?)?;

            let (tx, rx) = mpsc::channel();
            let ready = Arc::new(AtomicBool::new(false));
            let (r, gpu) = (ready.clone(), Gpu(man, dev.clone()));
            ACTIVE.fetch_add(1, Relaxed);
            thread::spawn(move || {
                let gpu = gpu;
                let one = ONE.lock().unwrap();
                DROPPED.store(0, Relaxed);
                STATUS.lock().unwrap().bytes = 0;
                if let Err(e) = with_mf(|| write(&rx, &gpu.0, m, &dir(), &r)) {
                    // 그래픽 장치가 초기화된 경우에는 영상이 다시 연결된 뒤 새 파일로 이어서 녹화한다.
                    if gpu.1.GetDeviceRemovedReason().is_ok() { fail(&e); } else { log::line("녹화오류", &e.to_string()); }
                }
                r.store(false, Relaxed);
                STATUS.lock().unwrap().since = None;
                drop(one);
                ACTIVE.fetch_sub(1, Relaxed);
            });
            *AUDIO.lock().unwrap() = Some(tx.clone());
            LISTEN.store(true, Relaxed);
            Ok(Self { tx, frames, ready })
        }
    }

    /// 다음 프레임을 그릴 곳. 준비 중이거나 압축이 밀려 있으면 None
    pub fn frame(&self) -> Result<Option<(IMFSample, ID3D11Texture2D, u32)>> {
        if !self.ready.load(Relaxed) { return Ok(None); }
        unsafe {
            let s = match self.frames.AllocateSample() {
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => { DROPPED.fetch_add(1, Relaxed); return Ok(None); }
                r => r?,
            };
            let b = s.GetBufferByIndex(0)?;
            b.SetCurrentLength(b.GetMaxLength()?)?;
            let d: IMFDXGIBuffer = b.cast()?;
            let mut tex: Option<ID3D11Texture2D> = None;
            d.GetResource(&ID3D11Texture2D::IID, &mut tex as *mut _ as _)?;
            Ok(Some((s, tex.unwrap(), d.GetSubresourceIndex()?)))
        }
    }

    pub fn send(&self, s: IMFSample, time: i64) { _ = self.tx.send(Msg::Video(s, time)); }
}

fn attributes(n: u32) -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n)?; }
    Ok(a.unwrap())
}

fn video_type(sub: &GUID, m: Mode) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (m.w as u64) << 32 | m.h as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (m.fps as u64) << 32 | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        for (k, v) in [(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0), (MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0), (MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0),
            (MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0), (MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0)] { t.SetUINT32(&k, v as u32)?; }
        Ok(t)
    }
}

fn audio_type(sub: &GUID, bytes_per_second: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        for (k, v) in [(MF_MT_AUDIO_BITS_PER_SAMPLE, 16), (MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32), (MF_MT_AUDIO_NUM_CHANNELS, 2), (MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)] { t.SetUINT32(&k, v)?; }
        Ok(t)
    }
}

/// 화면 크기와 프레임에 비례한 용량. 1080p 60fps 약 19Mbps, 1440p 60fps 약 33Mbps
fn bitrate(m: Mode) -> u32 { (m.w as u64 * m.h as u64 * m.fps as u64 * 3 / 20).min(200_000_000) as u32 }

fn open(man: &IMFDXGIDeviceManager, m: Mode, path: &Path) -> Result<(IMFSinkWriter, u32, u32)> {
    unsafe {
        let a = attributes(4)?;
        a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        // ponytail: 압축 전 프레임은 POOL로 제한하지만 압축된 데이터는 제한하지 않는다. 초당 수 MB도 못 쓰는 디스크라면 메모리에 쌓인다.
        a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, man)?;
        // 조각 단위로 저장하는 MP4. 프로그램이나 PC가 갑자기 꺼져도 그 전까지의 영상을 볼 수 있다.
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
        let w = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &a)?;
        let out = video_type(&MFVideoFormat_H264, m)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate(m))?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        let v = w.AddStream(&out)?;
        let s = w.AddStream(&audio_type(&MFAudioFormat_AAC, 24_000)?)?;
        let enc = attributes(1)?;
        enc.SetUINT32(&CODECAPI_AVEncMPVGOPSize, m.fps * 2)?; // 2초마다 찾아갈 수 있는 지점을 둔다
        w.SetInputMediaType(v, &video_type(&MFVideoFormat_NV12, m)?, &enc)?;
        w.SetInputMediaType(s, &audio_type(&MFAudioFormat_PCM, RATE as u32 * 4)?, None)?;
        w.BeginWriting()?;
        Ok((w, v, s))
    }
}

fn encoder(w: &IMFSinkWriter, stream: u32) -> Result<String> {
    unsafe {
        let mut t: Option<IMFTransform> = None;
        w.GetServiceForStream(stream, &GUID::zeroed(), &IMFTransform::IID, &mut t as *mut _ as _)?;
        let (mut s, mut n) = (PWSTR::null(), 0);
        t.unwrap().GetAttributes()?.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut s, &mut n)?;
        let name = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        Ok(name)
    }
}

fn write(rx: &Receiver<Msg>, man: &IMFDXGIDeviceManager, m: Mode, dir: &Path, ready: &AtomicBool) -> Result<()> {
    unsafe {
        std::fs::create_dir_all(dir)?;
        let path = &new_path(dir);
        // 내용이 없는 파일은 남기지 않는다.
        let discard = || _ = std::fs::remove_file(path);
        let (w, vs, aus) = open(man, m, path).inspect_err(|_| discard())?;
        ready.store(true, Relaxed);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        log::line("녹화", &format!("시작 {name} {m} encoder={}", encoder(&w, vs).unwrap_or_else(|_| "Microsoft".into())));

        let (mut start, mut last, mut frames, mut bytes, mut track) = (0i64, -1i64, 0u64, 0u64, Track::default());
        let mut held: Option<IMFSample> = None;
        let sound = |t: Vec<[f32; 2]>, end: i64| if t.is_empty() { Ok(()) } else { w.WriteSample(aus, &pcm(&t, end - t.len() as i64)?) };
        // 파일에는 프레임의 길이가 쌓인다. 실제 간격과 다르면 갈수록 소리와 어긋나므로, 다음 프레임이 올 때까지 하나를 들고 있다가 길이를 정한다.
        // 길이는 파일의 시간 눈금(1초에 fps x 1000)으로 반올림된다. 눈금에 맞춘 시각의 차이를 써야 반올림 오차가 쌓이지 않는다.
        let tick = m.fps as i64 * 1000;
        let show = |s: IMFSample, len: i64| { s.SetSampleDuration(len)?; w.WriteSample(vs, &s) };
        let mut run = || -> Result<()> {
            for msg in rx {
                match msg {
                    Msg::Video(s, t) => {
                        if frames == 0 { start = t; STATUS.lock().unwrap().since = Some(Instant::now()); }
                        let t = scale(scale(t - start, tick, 10_000_000), 10_000_000, tick);
                        if t <= last { continue; }
                        s.SetSampleTime(t)?;
                        if let Some(h) = held.replace(s) { show(h, t - last)?; }
                        last = t;
                        frames += 1;
                        let p = track.fill(samples(t));
                        sound(p, track.written)?;
                        if frames % 30 == 0 {
                            let mut st = MF_SINK_WRITER_STATISTICS { cb: size_of::<MF_SINK_WRITER_STATISTICS>() as u32, ..Default::default() };
                            w.GetStatistics(vs, &mut st)?;
                            bytes = st.qwByteCountProcessed;
                            STATUS.lock().unwrap().bytes = bytes;
                        }
                    }
                    Msg::Audio(p, rate, t) if frames > 0 => { let p = track.place(&p, rate, samples(t - start)); sound(p, track.written)?; }
                    Msg::Audio(..) => {}
                }
            }
            held.take().map_or(Ok(()), |h| show(h, 10_000_000 / m.fps as i64))
        };
        let r = run();
        if frames == 0 {
            drop(w);
            discard();
            return r;
        }
        // 쓰다가 실패했어도 그때까지의 내용은 마무리해 본다.
        let f = w.Finalize();
        log::line("녹화", &format!("끝 {name} seconds={:.1} frames={frames} dropped={} audio_gaps={} bytes={bytes}", last as f64 / 1e7, DROPPED.load(Relaxed), track.gaps));
        r.and(f)?;
        STATUS.lock().unwrap().saved = name;
        Ok(())
    }
}

/// t * mul / div를 반올림한 값
fn scale(t: i64, mul: i64, div: i64) -> i64 { ((t as i128 * mul as i128 + div as i128 / 2).div_euclid(div as i128)) as i64 }

fn samples(t: i64) -> f64 { t as f64 * RATE as f64 / 1e7 }

/// 16비트 PCM. at은 첫 샘플의 위치
fn pcm(p: &[[f32; 2]], at: i64) -> Result<IMFSample> {
    unsafe {
        let len = p.len() as u32 * 4;
        let b = MFCreateMemoryBuffer(len)?;
        let mut d = std::ptr::null_mut();
        b.Lock(&mut d, None, None)?;
        for (i, v) in p.iter().flatten().enumerate() { *(d as *mut i16).add(i) = (v * 32767.0) as i16; }
        b.Unlock()?;
        b.SetCurrentLength(len)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        let time = |n: i64| n * 10_000_000 / RATE;
        s.SetSampleTime(time(at))?;
        s.SetSampleDuration(time(at + p.len() as i64) - time(at))?;
        Ok(s)
    }
}

/// 소리를 영상 시각에 맞춘다. 캡처보드의 시계는 PC와 조금 달라서 그대로 이으면 오래 녹화할수록 어긋난다.
/// 위치는 48kHz 샘플 단위다.
#[derive(Default)]
struct Track { written: i64, part: f64, drift: f64, gaps: u64 }

impl Track {
    /// 묶음 하나를 at 위치에 이어 붙인다. 평균 2ms 넘게 어긋나면 묶음마다 1샘플씩 늘이거나 줄인다.
    fn place(&mut self, p: &[[f32; 2]], rate: u32, at: f64) -> Vec<[f32; 2]> {
        let mut out = Vec::new();
        let err = at - self.written as f64;
        // 시작할 때와 0.1초 넘게 어긋날 때는 무음을 넣거나 묶음을 버려 바로 맞춘다.
        if self.written == 0 || err.abs() > RATE as f64 / 10.0 {
            // 10초 넘게 앞선 시각은 PC가 절전에서 깨어난 경우다. 그 사이의 무음은 만들지 않는다.
            if !(0.0..RATE as f64 * 10.0).contains(&err) { return out; }
            if self.written > 0 { self.gaps += 1; }
            out.resize(err as usize, [0.0; 2]);
            self.drift = 0.0;
        } else { self.drift += (err - self.drift) * 0.02; }
        self.part += p.len() as f64 * RATE as f64 / rate as f64;
        let mut n = self.part as usize;
        self.part -= n as f64; // 44.1kHz 입력에서 남는 소수점 아래
        if self.drift > 96.0 { n += 1; self.drift -= 1.0; } else if self.drift < -96.0 { n -= n.min(1); self.drift += 1.0; }
        stretch(p, n, &mut out);
        self.written += out.len() as i64;
        out
    }

    /// 소리가 0.5초 넘게 오지 않으면 무음으로 채운다. 영상은 계속 저장된다.
    fn fill(&mut self, now: f64) -> Vec<[f32; 2]> {
        let late = now - self.written as f64;
        if late < RATE as f64 / 2.0 { return Vec::new(); }
        let n = (late - RATE as f64 / 5.0).min(RATE as f64 * 10.0) as usize; // 나머지는 다음 프레임에서 채운다
        if self.written > 0 { self.gaps += 1; }
        self.written += n as i64;
        vec![[0.0; 2]; n]
    }
}

/// p를 n개로 늘이거나 줄여 out 뒤에 붙인다.
// ponytail: 선형 보간이라 48kHz가 아닌 입력은 높은 소리가 조금 약해진다. 문제가 되면 Windows 리샘플러로 바꾼다.
fn stretch(p: &[[f32; 2]], n: usize, out: &mut Vec<[f32; 2]>) {
    if n == p.len() { return out.extend_from_slice(p); }
    let k = p.len().saturating_sub(1) as f64 / n.saturating_sub(1).max(1) as f64;
    out.extend((0..n).map(|i| {
        let x = i as f64 * k;
        let (a, f) = (p[x as usize], x.fract() as f32);
        let b = p[(x as usize + 1).min(p.len() - 1)];
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 캡처보드 시계가 ppm만큼 다르고 도착 시각이 흔들릴 때, 끝에서 남는 차이(ms)와 무음 처리 횟수
    fn run(rate: u32, ppm: f64) -> (f64, u64) {
        let (mut t, p) = (Track::default(), vec![[0.5f32; 2]; rate as usize / 200]);
        let mut worst = 0f64;
        for i in 0..200 * 600 {
            let at = i as f64 * p.len() as f64 * 48e3 / rate as f64 * (1.0 + ppm / 1e6) + if i % 3 == 0 { 48.0 } else { 0.0 };
            let before = t.written as f64;
            t.place(&p, rate, at);
            if i > 200 { worst = worst.max((at - before).abs()); }
        }
        (worst / 48.0, t.gaps)
    }

    #[test]
    fn audio_follows_the_video_clock() {
        for (rate, ppm) in [(48000, 0.0), (48000, 300.0), (48000, -300.0), (44100, 100.0)] {
            let (ms, gaps) = run(rate, ppm);
            assert!(ms < 5.0 && gaps == 0, "{rate} {ppm}: {ms:.1}ms {gaps}");
        }
    }

    #[test]
    fn silence_replaces_missing_audio() {
        let (mut t, p) = (Track::default(), [[0.5f32; 2]; 240]);
        assert_eq!(t.place(&p, 48000, -240.0).len(), 0); // 영상보다 먼저 온 소리
        assert_eq!(t.place(&p, 48000, 100.0).len(), 340);
        assert_eq!(t.fill(20_000.0).len(), 0);
        assert_eq!(t.fill(48_000.0).len(), 48_000 - 9_600 - 340);
        assert_eq!(t.place(&p, 48000, 48_000.0)[..9_600], [[0.0; 2]; 9_600]);
        assert_eq!((t.written, t.gaps), (48_240, 2));
        assert_eq!(t.place(&p, 48000, 1e10).len(), 0); // 절전에서 깨어난 뒤
        assert_eq!(t.fill(1e10).len(), 480_000);
    }

    #[test]
    fn keeps_existing_files() {
        let d = std::env::temp_dir().join("thundercap-test-names");
        std::fs::create_dir_all(&d).unwrap();
        let a = new_path(&d);
        std::fs::write(&a, "").unwrap();
        assert_ne!(new_path(&d), a);
        std::fs::remove_file(a).unwrap();
    }
}
