use std::collections::VecDeque;

/// 5 minutes at 1 Hz.
pub const HISTORY: usize = 300;

/// Minimal xorshift generator so the spike needs no `rand` dependency.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next_f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Bounded random walk with mean reversion.
#[derive(Debug, Clone)]
pub struct Walk {
    pub value: f32,
    pub min: f32,
    pub max: f32,
    step: f32,
    pub history: VecDeque<f32>,
}

impl Walk {
    pub fn new(min: f32, max: f32, step: f32, start: f32) -> Self {
        Self {
            value: start,
            min,
            max,
            step,
            history: std::iter::repeat_n(start, HISTORY).collect(),
        }
    }

    pub fn tick(&mut self, rng: &mut Rng) {
        let span = self.max - self.min;
        let noise = (rng.next_f32() - 0.5) * 2.0 * self.step * span;
        let pull = ((self.min + self.max) / 2.0 - self.value) * 0.03;
        self.value = (self.value + noise + pull).clamp(self.min, self.max);
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(self.value);
    }

    pub fn fraction(&self) -> f32 {
        (self.value - self.min) / (self.max - self.min)
    }
}

/// Every metric the dashboards and widget display.
#[derive(Debug, Clone)]
pub struct MockMetrics {
    rng: Rng,
    pub cpu: Walk,
    pub cpu_temp: Walk,
    pub memory: Walk,
    pub gpu: Walk,
    pub gpu_temp: Walk,
    pub vram: Walk,
    pub disk: Walk,
    pub net_down: Walk,
    pub net_up: Walk,
    pub latency: Walk,
}

impl MockMetrics {
    pub fn new(seed: u64) -> Self {
        let mut m = Self {
            rng: Rng::new(seed),
            cpu: Walk::new(2.0, 98.0, 0.08, 30.0),
            cpu_temp: Walk::new(35.0, 92.0, 0.04, 55.0),
            memory: Walk::new(20.0, 95.0, 0.02, 58.0),
            gpu: Walk::new(0.0, 100.0, 0.10, 40.0),
            gpu_temp: Walk::new(32.0, 88.0, 0.04, 50.0),
            vram: Walk::new(10.0, 90.0, 0.02, 45.0),
            disk: Walk::new(0.0, 100.0, 0.12, 15.0),
            net_down: Walk::new(0.0, 120.0, 0.15, 30.0),
            net_up: Walk::new(0.0, 40.0, 0.15, 6.0),
            latency: Walk::new(8.0, 140.0, 0.08, 24.0),
        };
        for _ in 0..HISTORY {
            m.tick();
        }
        m
    }

    pub fn tick(&mut self) {
        let rng = &mut self.rng;
        for w in [
            &mut self.cpu,
            &mut self.cpu_temp,
            &mut self.memory,
            &mut self.gpu,
            &mut self.gpu_temp,
            &mut self.vram,
            &mut self.disk,
            &mut self.net_down,
            &mut self.net_up,
            &mut self.latency,
        ] {
            w.tick(rng);
        }
    }
}
