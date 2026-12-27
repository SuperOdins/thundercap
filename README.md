# ThunderCap

캡처보드에 연결한 게임기의 소리와 화면을 PC에서 초저지연으로 재생하는 Windows 프로그램입니다. Rust로 만든 네이티브 앱입니다.

<img src="docs/ko.png" width="402" alt="ThunderCap 설정 창">

## 만든 이유

PC 옆에서 게임기를 하려니 캡처보드에 사운드 분배기까지 따로 사야 하는 게 너무 짜증났습니다. 캡처보드 프로그램은 느리고 무거웠습니다. 그래서 직접 만들었습니다.

닌텐도와 플레이스테이션으로 써 봤는데 잘 됩니다.

## 기능

- **소리:** 캡처보드 소리를 스피커나 헤드폰으로 바로 재생합니다. PC 소리와 함께 들을 수 있습니다.
- **초저지연 모드:** 출력 장치를 혼자 써서 지연을 더 줄입니다. 켜면 다른 프로그램 소리는 나오지 않습니다.
- **영상:** 별도 창으로 보여 줍니다. 더블클릭이나 F11로 전체 화면이 됩니다.
- **게임기 HDR:** HDR 영상을 일반 모니터에 맞게 변환하고, 밝기를 조절할 수 있습니다. 게임기에서 HDR을 껐다면 앱에서도 "게임기 HDR"을 꺼 주세요.
- **녹화:** 버튼 하나로 MP4(H.264)로 저장합니다. 그래픽 카드로 압축해서 재생 지연이 늘지 않습니다. 영상은 화면에 보이는 색과 밝기로, 소리는 앱 음량과 관계없이 원래 크기로 저장합니다. 녹화 중에 프로그램이 갑자기 꺼져도 그 전까지의 영상은 남습니다. 파일은 동영상 폴더의 `ThunderCap`에 저장합니다.
- **장치 선택:** 소리 입력, 소리 출력, 영상 장치를 앱에서 고릅니다.
- **언어:** 한국어, 영어, 일본어, 중국어를 지원합니다. 처음에는 Windows 언어를 따릅니다.
- **트레이:** 창을 닫아도 계속 재생됩니다. 종료는 트레이 아이콘을 오른쪽 클릭하면 됩니다.

## 지연

제 PC에서 프로그램이 계산한 값입니다. 캡처보드 내부, 스피커, 모니터의 지연은 들어 있지 않습니다.

| 항목 | 지연 |
|---|---|
| 소리, 기본 | 약 37ms |
| 소리, 초저지연 모드 | 약 17ms |
| 영상, 1440p 60fps | 약 9ms |
| 영상, 1440p 60fps HDR | 약 17ms |

GPU를 많이 쓰는 프로그램과 함께 켜면 HDR이나 120fps 이상에서 프레임이 빠질 수 있습니다.

## 자원 사용량

Ryzen 7 9700X에서 잰 값입니다. CPU는 논리 코어 1개를 100%로 봤습니다. 이 CPU는 논리 코어가 16개라서 작업 관리자에는 16분의 1로 나옵니다(25%라면 약 1.6%). 영상은 다른 프로그램이 CPU를 거의 다 쓰는 상태에서 쟀습니다. GPU 사용량은 따로 재지 않았습니다.

| 상태 | CPU (코어 1개 기준) | 메모리 |
|---|---|---|
| 소리만, 창 숨김 | 약 1~2% | 약 90~100MB |
| 소리만, 창 표시 | 약 5~7% | 약 90~100MB |
| 소리와 영상 1440p 60fps | 약 25% | 약 205MB |
| 소리와 영상 1440p 60fps HDR | 약 20~28% | 약 150MB |

녹화하면 CPU가 약 6%포인트(코어 1개 기준), 메모리가 약 50MB 늘었습니다. 신호가 없는 화면을 1440p 60fps HDR로 녹화하며 잰 값입니다. 실제 게임을 1080p 60fps HDR로 녹화했을 때는 약 3%포인트, 약 57MB였습니다.

녹화 파일은 1시간에 약 8.5GB(1080p 60fps), 15GB(1440p 60fps)로 설정했습니다. 움직임이 적은 화면은 더 작습니다.

실행 파일은 약 6MB입니다.

## 지원 장비

- Windows 11과 AVerMedia Live Gamer Ultra 2.1에서 시험했습니다.
- 다른 캡처보드도 앱에서 고를 수 있지만, 실제 제품으로 확인하지는 못했습니다. 써 보신 결과를 Issues에 남겨 주시면 도움이 됩니다.
- 영상은 NV12나 P010 형식을 보내는 장치만 지원합니다. YUY2나 MJPEG만 보내는 장치는 소리만 쓸 수 있습니다.

## 설치

[Releases](https://github.com/SuperOdins/thundercap/releases)에서 zip 파일을 받아 압축을 풀고 `thundercap.exe`를 실행하면 됩니다. 따로 설치할 것은 없습니다.

서명하지 않은 프로그램이라 Windows가 "PC 보호" 창을 띄울 수 있습니다. "추가 정보"를 누르고 "실행"을 누르면 됩니다. 걱정되시면 아래 방법으로 직접 빌드해 주세요.

창 없이 소리만 쓰려면 `thundercap-cli.exe`를 실행합니다. 장치 이름은 `--list`로 볼 수 있습니다.

캡처보드를 쓰는 다른 프로그램(RECentral, OBS 등)은 먼저 종료해야 합니다.

## 직접 빌드

[Rust](https://rustup.rs)와 Visual Studio C++ 빌드 도구가 필요합니다. Rust 1.101에서 확인했습니다.

```
git clone https://github.com/SuperOdins/thundercap
cd thundercap
cargo build --release
target\release\thundercap.exe
```

## 로그

문제를 찾기 위해 장치 이름, 설정, 연결 상태, 오류, 지연, 끊김 횟수, CPU 사용률, 녹화 파일 이름을 `%LOCALAPPDATA%\ThunderCap\log`에 14일 동안 저장합니다. 로그에는 소리와 영상이 들어가지 않으며, 외부로 보내지도 않습니다.

## 기능 요청

원하는 기능이 있으면 [Issues](https://github.com/SuperOdins/thundercap/issues)에 남겨 주세요. 추가하겠습니다. 문제를 알려 주실 때는 캡처보드 이름과 로그 파일을 함께 올려 주시면 도움이 됩니다.

## 라이선스

[MIT](LICENSE)

## English

An ultra-low-latency capture card player for Windows, written in native Rust.

<img src="docs/en.png" width="402" alt="ThunderCap settings window">

I just wanted to play my consoles next to my PC, and having to buy a capture card and then a sound splitter on top of it was driving me crazy. So I made this. It works well with my Nintendo and PlayStation.

- Plays capture card audio through your speakers or headphones, mixed with PC sound: about 37 ms, or 17 ms in ultra-low latency mode
- Shows video in its own window: about 9 ms at 1440p 60fps, 17 ms with HDR
- Converts console HDR for a normal monitor, with a brightness slider
- One-click MP4 recording, encoded on the GPU with no added playback latency
- Korean, English, Japanese and Chinese interface

These latencies are calculated by the app and do not include the capture card, speakers or monitor. Tested on Windows 11 with the AVerMedia Live Gamer Ultra 2.1 only. You can select other devices, but video needs NV12 or P010 output.

Download the zip from [Releases](https://github.com/SuperOdins/thundercap/releases), unzip it and run `thundercap.exe`. The app is not code-signed, so Windows SmartScreen may warn you: click "More info", then "Run anyway". To build it yourself, install [Rust](https://rustup.rs) and the Visual Studio C++ build tools, then run `cargo build --release`.

Want a feature? Tell me in Issues and I'll add it.
