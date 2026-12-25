//! 입력 장치와 출력 장치는 서로 다른 시계로 움직인다. 대기열이 비거나 쌓이지 않도록
//! 재생 속도를 최대 0.3% 안에서 조절하고, 샘플레이트가 다르면 같이 변환한다.
use std::collections::VecDeque;

const MAX_ADJ: f64 = 0.003;

pub struct Bridge {
    q: VecDeque<[f32; 2]>,
    frac: f64,
    in_rate: f64,
    out_rate: f64,
    adj: f64,
    /// 꺼낸 직후 남아 있어야 하는 최소 프레임. 끊기면 늘어난다.
    // ponytail: 늘어난 여유는 재시작 전까지 줄지 않는다. 문제가 되면 일정 시간 뒤 줄이는 규칙을 추가.
    target: f64,
    low: f64,
    seen: usize,
    warm: bool,
    was_short: bool,
    pub underruns: u64,
}

impl Bridge {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let r = in_rate as f64;
        Self { q: VecDeque::with_capacity(in_rate as usize), frac: 0.0, in_rate: r, out_rate: out_rate as f64,
            adj: 0.0, target: r * 0.0055, low: f64::MAX, seen: 0, warm: false, was_short: false, underruns: 0 }
    }

    pub fn push(&mut self, f: [f32; 2]) {
        if self.q.len() < self.in_rate as usize { self.q.push_back(f); }
    }

    /// 대기 중인 소리 길이(초)
    pub fn queued(&self) -> f64 { self.q.len() as f64 / self.in_rate }
    pub fn margin_ms(&self) -> f64 { self.target / self.in_rate * 1e3 }

    /// out을 채운다. live는 입력 장치가 최근에 데이터를 보냈는지 여부.
    pub fn pull(&mut self, out: &mut [[f32; 2]], live: bool) {
        let step = self.in_rate / self.out_rate * (1.0 + self.adj);
        let mut short = false;
        for o in out.iter_mut() {
            if self.q.len() < 4 { *o = [0.0; 2]; short = true; continue; }
            let t = self.frac as f32;
            for c in 0..2 {
                let (a, b, d, e) = (self.q[0][c], self.q[1][c], self.q[2][c], self.q[3][c]);
                // Catmull-Rom 보간
                o[c] = b + 0.5 * t * (d - a + t * (2.0 * a - 5.0 * b + 4.0 * d - e + t * (3.0 * (b - d) + e - a)));
            }
            self.frac += step;
            while self.frac >= 1.0 { self.frac -= 1.0; self.q.pop_front(); }
        }
        if !live { self.warm = false; self.low = f64::MAX; self.seen = 0; self.adj = 0.0; self.was_short = false; return; }
        // 입력이 잠시 멈춘 동안은 한 번의 끊김으로 센다. 매번 세면 지연이 계속 늘어난다.
        let first_short = short && !self.was_short;
        self.was_short = short;
        if first_short && self.warm {
            self.underruns += 1;
            self.target = (self.target + self.in_rate * 0.001).min(self.in_rate * 0.020);
        }
        // 크게 밀렸으면 속도 조절을 기다리지 않고 바로 버린다.
        let keep = self.target + self.in_rate * if self.warm { 0.015 } else { 0.004 };
        if self.q.len() as f64 > keep {
            self.q.drain(..self.q.len() - self.target as usize);
            self.low = f64::MAX;
        }
        self.low = self.low.min(self.q.len() as f64);
        self.seen += out.len();
        if self.seen as f64 >= self.out_rate * 0.5 {
            self.adj = ((self.low - self.target) / self.in_rate / 2.0).clamp(-MAX_ADJ, MAX_ADJ);
            self.low = f64::MAX;
            self.seen = 0;
            self.warm = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 입력 시계가 ppm만큼 어긋난 채 secs초 동안 1kHz 사인을 흘린다.
    fn sim(in_rate: u32, out_rate: u32, ppm: f64, secs: usize) -> (Bridge, Vec<f32>) {
        let mut b = Bridge::new(in_rate, out_rate);
        let (mut due, mut n, mut res) = (0.0, 0u64, vec![]);
        let block = in_rate as usize * 3 / 1000;
        let mut out = vec![[0.0; 2]; out_rate as usize / 100];
        for _ in 0..secs * 100 {
            due += in_rate as f64 * 0.01 * (1.0 + ppm / 1e6);
            while due >= block as f64 {
                due -= block as f64;
                for _ in 0..block {
                    let s = (n as f64 * 1000.0 * std::f64::consts::TAU / in_rate as f64).sin() as f32 * 0.5;
                    b.push([s, s]);
                    n += 1;
                }
            }
            b.pull(&mut out, true);
            res.extend(out.iter().map(|f| f[0]));
        }
        (b, res)
    }

    #[test]
    fn drift_never_grows_delay_or_clicks() {
        for (i, o) in [(48000, 48000), (48000, 44100), (44100, 48000)] {
            for ppm in [-500.0, 0.0, 500.0] {
                let (early, _) = sim(i, o, ppm, 20);
                let (late, out) = sim(i, o, ppm, 120);
                assert!(late.queued() < 0.012, "{i}->{o} {ppm}ppm queued {}", late.queued());
                assert_eq!(early.underruns, late.underruns, "{i}->{o} {ppm}ppm keeps underrunning");
                // 1kHz, 진폭 0.5 사인의 이웃 샘플 차이는 0.0713 이하. 크면 끊김이다.
                let tail = &out[out.len() - o as usize * 60..];
                let jump = tail.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
                assert!(jump < 0.075, "{i}->{o} {ppm}ppm jump {jump}");
            }
        }
    }

    #[test]
    fn short_stall_adds_little_delay() {
        let (mut b, _) = sim(48000, 48000, 0.0, 5);
        let (margin, mut out) = (b.margin_ms(), vec![[0.0; 2]; 240]);
        for _ in 0..20 { b.pull(&mut out, true); }
        assert!(b.margin_ms() <= margin + 1.01, "{} -> {}", margin, b.margin_ms());
    }

    #[test]
    fn stalled_input_is_silent_and_recovers() {
        let (mut b, _) = sim(48000, 48000, 0.0, 5);
        let (before, mut out) = (b.underruns, vec![[1.0; 2]; 480]);
        for _ in 0..100 { b.pull(&mut out, false); }
        assert_eq!(b.underruns, before);
        assert!(out.iter().all(|f| *f == [0.0; 2]));
        for _ in 0..48000 { b.push([0.1; 2]); }
        b.pull(&mut out, true);
        assert!(b.queued() < 0.01);
    }
}
