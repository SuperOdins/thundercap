//! 화면 언어. 번역은 쓰는 자리에 [한국어, 영어, 일본어, 중국어] 순서로 함께 적는다. 로그의 분류 이름은 번역하지 않는다.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

pub const NAMES: [&str; 4] = ["한국어", "English", "日本語", "中文"];
const CODES: [&str; 4] = ["ko", "en", "ja", "zh"];
/// 정하지 않았으면 usize::MAX
static LANG: AtomicUsize = AtomicUsize::new(usize::MAX);

pub fn set(i: usize) { LANG.store(i.min(3), Relaxed); }

pub fn tr(v: [&'static str; 4]) -> &'static str {
    if LANG.load(Relaxed) > 3 { set(system()); }
    v[LANG.load(Relaxed)]
}

pub fn code(i: usize) -> &'static str { CODES[i] }

pub fn parse(s: &str) -> Option<usize> { CODES.iter().position(|c| *c == s) }

/// Windows 표시 언어. 네 언어가 아니면 영어
pub fn system() -> usize { from_id(unsafe { GetUserDefaultUILanguage() }) }

fn from_id(id: u16) -> usize { match id & 0x3ff { 0x12 => 0, 0x11 => 2, 0x04 => 3, _ => 1 } }

#[test]
fn maps_windows_languages() {
    assert_eq!([0x0412, 0x0409, 0x0411, 0x0804, 0x0404, 0x0407].map(from_id), [0, 1, 2, 3, 3, 1]);
    assert_eq!((parse("ja"), parse("xx")), (Some(2), None));
}
