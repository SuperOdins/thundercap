mod bridge;
pub mod engine;
pub mod lang;
pub mod log;
pub mod record;
pub mod video;

/// 이름이 똑같은 장치를 먼저, 없으면 일부가 맞는 첫 장치를 고른다.
fn best<'a>(names: impl Iterator<Item = &'a str> + Clone, part: &str) -> Option<usize> {
    names.clone().position(|n| n == part).or_else(|| names.clone().position(|n| n.contains(part)))
}

#[test]
fn prefers_the_exact_device_name() {
    let n = ["USB Video Device", "USB Video"];
    assert_eq!(["USB Video", "Device", "x"].map(|p| best(n.into_iter(), p)), [Some(1), Some(0), None]);
}
