//! 콘솔 버전. 상태를 한 줄로 보여 준다.
use thundercap::{engine::{self, Info, Settings}, lang::tr};
use std::{io::Write, time::{Duration, Instant}};
use windows::{Win32::System::Console::SetConsoleCtrlHandler, core::BOOL};

/// Ctrl+C나 창 닫기. false를 돌려주면 Windows가 이어서 프로그램을 끝낸다.
unsafe extern "system" fn on_close(_: u32) -> BOOL { engine::stop(); false.into() }

const HELP: [&str; 4] = ["사용법: thundercap-cli [옵션]
  --in <이름 일부>    입력 장치 (기본: Live Gamer HDMI)
  --out <이름 일부>   출력 장치 (기본: Windows 기본 출력)
  --exclusive         출력 독점. 지연이 가장 짧지만 다른 프로그램 소리는 나오지 않음
  --volume <0-100>    음량 (기본 100)
  --list              장치 목록", "Usage: thundercap-cli [options]
  --in <part of name>   Input device (default: Live Gamer HDMI)
  --out <part of name>  Output device (default: Windows default output)
  --exclusive           Exclusive output. Lowest latency, but other programs are silent
  --volume <0-100>      Volume (default 100)
  --list                List devices", "使い方: thundercap-cli [オプション]
  --in <名前の一部>    入力デバイス (既定: Live Gamer HDMI)
  --out <名前の一部>   出力デバイス (既定: Windowsの既定の出力)
  --exclusive          出力を独占。遅延は最小ですが、他のプログラムの音は出ません
  --volume <0-100>     音量 (既定 100)
  --list               デバイス一覧", "用法: thundercap-cli [选项]
  --in <部分名称>    输入设备（默认: Live Gamer HDMI）
  --out <部分名称>   输出设备（默认: Windows 默认输出）
  --exclusive        独占输出。延迟最低，但其他程序没有声音
  --volume <0-100>   音量（默认 100）
  --list             设备列表"];

fn parse() -> Result<Option<(Settings, f32)>, String> {
    let mut s = Settings { input: engine::DEFAULT_INPUT.into(), ..Default::default() };
    let mut volume = 100.0;
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut val = || a.next().ok_or(format!("{k}: {}", tr(["값이 필요합니다", "a value is required", "値が必要です", "需要一个值"])));
        match k.as_str() {
            "--in" => s.input = val()?,
            "--out" => s.output = Some(val()?),
            "--exclusive" => s.exclusive = true,
            "--volume" => volume = val()?.parse::<f32>().ok().filter(|v| (0.0..=100.0).contains(v)).ok_or(tr(["음량은 0-100입니다", "Volume must be 0-100", "音量は0-100で指定してください", "音量范围为 0-100"]))?,
            "--list" => return Ok(None),
            _ => return Err(tr(HELP).into()),
        }
    }
    Ok(Some((s, volume)))
}

const IN: [&str; 4] = ["입력", "Input", "入力", "输入"];
const OUT: [&str; 4] = ["출력", "Output", "出力", "输出"];

fn main() {
    let (s, volume) = match parse() {
        Ok(Some(v)) => v,
        Ok(None) => {
            match engine::device_names() {
                Ok((i, o)) => { i.iter().for_each(|n| println!("{}: {n}", tr(IN))); o.iter().for_each(|n| println!("{}: {n}", tr(OUT))); }
                Err(e) => { eprintln!("{e}"); std::process::exit(1) }
            }
            return;
        }
        Err(e) => { eprintln!("{e}"); std::process::exit(2) }
    };
    println!("{}", tr(["캡처보드 소리 재생 중. 끝내려면 이 창을 닫거나 Ctrl+C.", "Playing capture card audio. Close this window or press Ctrl+C to stop.", "キャプチャボードの音声を再生中。終了するにはこのウィンドウを閉じるか Ctrl+C を押してください。", "正在播放采集卡声音。关闭此窗口或按 Ctrl+C 结束。"]));
    engine::set_gain(volume / 100.0);
    unsafe { _ = SetConsoleCtrlHandler(Some(on_close), true); }
    engine::start(s);
    let (start, mut shown) = (Instant::now(), Info::default());
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let (i, s) = (engine::info(), engine::stats());
        if i != shown {
            if i.error.is_empty() { println!("\n{}: {}\n{}: {}", tr(IN), i.input, tr(OUT), i.output); } else { println!("\n{} ({})", i.error, tr(["다시 연결 중", "reconnecting", "再接続中", "正在重新连接"])); }
            shown = i;
        }
        let db = if s.peak > 0.0 { format!("{:.0}dB", 20.0 * s.peak.log10()) } else { tr(["무음", "silent", "無音", "静音"]).into() };
        if s.live {
            print!("\r[{}s] {} {:.1}ms | {} {db} | {} {} | {} {} | {} {:.1}ms      ", start.elapsed().as_secs(), tr(["지연", "latency", "遅延", "延迟"]), s.latency_ms, tr(IN),
                tr(["끊김", "dropouts", "途切れ", "中断"]), s.underruns, tr(["늦은 처리", "late", "処理遅れ", "处理超时"]), s.late, tr(["여유", "margin", "余裕", "余量"]), s.margin_ms);
        } else { print!("\r{}...                                              ", tr(["입력 신호를 기다리는 중", "Waiting for input", "入力信号を待っています", "正在等待输入信号"])); }
        _ = std::io::stdout().flush();
    }
}
