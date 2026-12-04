use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration);

    fn sleep_until(&self, deadline: Duration) {
        let now = self.now();
        if deadline > now {
            self.sleep(deadline - now);
        }
    }
}

#[derive(Debug)]
pub struct SystemClock {
    epoch: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[derive(Debug, Default)]
struct FakeState {
    now: Duration,
}

#[derive(Debug)]
pub struct FakeClock {
    state: Mutex<FakeState>,
    tick: Condvar,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self {
            state: Mutex::new(FakeState::default()),
            tick: Condvar::new(),
        }
    }
}

impl FakeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn advance(&self, duration: Duration) {
        let mut state = self.state.lock().unwrap();
        state.now += duration;
        self.tick.notify_all();
    }

    pub fn set(&self, now: Duration) {
        let mut state = self.state.lock().unwrap();
        if now > state.now {
            state.now = now;
            self.tick.notify_all();
        }
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.state.lock().unwrap().now
    }

    fn sleep(&self, duration: Duration) {
        let mut state = self.state.lock().unwrap();
        state.now += duration;
        self.tick.notify_all();
    }

    fn sleep_until(&self, deadline: Duration) {
        let mut state = self.state.lock().unwrap();
        if deadline > state.now {
            state.now = deadline;
            self.tick.notify_all();
        }
    }
}

pub fn system_clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock::default())
}

pub fn duration_ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

pub fn secs(value: f64) -> Duration {
    Duration::from_secs_f64(value.max(0.0))
}
