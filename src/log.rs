//! 분석용 로그. %LOCALAPPDATA%\ThunderCap\log\날짜.log 에 한 줄씩 남긴다(시각, 종류, 값).
//! 소리 처리 스레드에서는 부르지 않는다. 파일 쓰기가 재생을 막을 수 있다.
use std::{fs, io::Write, path::PathBuf, time::Duration};
use windows::Win32::{Foundation::FILETIME, System::{SystemInformation::GetLocalTime, Threading::GetSystemTimes}};

const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);

pub fn dir() -> PathBuf { PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("ThunderCap").join("log") }

/// 줄마다 파일을 열고 닫아, 프로그램이 갑자기 끝나도 앞의 기록이 남는다.
pub fn line(kind: &str, text: &str) {
    let t = unsafe { GetLocalTime() };
    let d = dir();
    _ = fs::create_dir_all(&d);
    let name = format!("{:04}-{:02}-{:02}.log", t.wYear, t.wMonth, t.wDay);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(d.join(name)) {
        let s = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}\t{kind}\t{}\n", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds,
            text.replace(['\r', '\n'], " "));
        _ = f.write_all(s.as_bytes());
    }
}

/// 14일이 지난 로그를 지운다. 이 폴더의 .log 파일만 대상이다.
pub fn prune() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|a| a > KEEP));
        if old && e.path().extension().is_some_and(|x| x == "log") { _ = fs::remove_file(e.path()); }
    }
}

/// PC 전체 CPU 사용률. 지난 호출 이후의 평균(%)이다.
#[derive(Default)]
pub struct Cpu { idle: u64, total: u64 }

impl Cpu {
    pub fn percent(&mut self) -> f64 {
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.is_err() { return 0.0; }
        let n = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        let (idle, total) = (n(i), n(k) + n(u)); // 커널 시간에 유휴 시간이 들어 있다
        let (di, dt) = (idle - self.idle, total - self.total);
        (self.idle, self.total) = (idle, total);
        if dt == 0 { 0.0 } else { 100.0 * (1.0 - di as f64 / dt as f64) }
    }
}
