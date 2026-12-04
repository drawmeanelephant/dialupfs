use crate::clock::{Clock, SystemClock};
use crate::modem::Modem;
use crate::scheduler::{Direction, Transfer};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct Link {
    clock: Arc<dyn Clock>,
    modem: Arc<Modem>,
    latency: Duration,
    jitter: Duration,
    random: Arc<Mutex<Jitter>>,
}

#[derive(Debug, Clone)]
struct Jitter {
    state: u64,
}

impl Jitter {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0xD1B5_4A32_D192_ED03
            } else {
                seed
            },
        }
    }

    fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn below(&mut self, bound_nanos: u64) -> Duration {
        if bound_nanos == 0 {
            return Duration::ZERO;
        }
        Duration::from_nanos(self.next() % (bound_nanos + 1))
    }
}

impl Link {
    pub fn new(
        clock: Arc<dyn Clock>,
        modem: Arc<Modem>,
        latency: Duration,
        jitter: Duration,
        seed: u64,
    ) -> Self {
        Self {
            clock,
            modem,
            latency,
            jitter,
            random: Arc::new(Mutex::new(Jitter::new(seed))),
        }
    }

    pub fn system(modem: Arc<Modem>, latency: Duration, jitter: Duration, seed: u64) -> Self {
        Self::new(
            Arc::new(SystemClock::default()),
            modem,
            latency,
            jitter,
            seed,
        )
    }

    pub fn latency(&self) -> Duration {
        self.latency
    }

    pub fn jitter(&self) -> Duration {
        self.jitter
    }

    pub fn begin_operation(&self) -> Duration {
        let extra = self
            .random
            .lock()
            .unwrap()
            .below(self.jitter.as_nanos() as u64);
        let delay = self.latency + extra;
        if !delay.is_zero() {
            self.clock.sleep(delay);
        }
        delay
    }

    pub fn transfer(&self, direction: Direction, payload_bytes: u64) -> Transfer {
        let transfer = self.modem.scheduler().reserve(direction, payload_bytes);
        self.modem.scheduler().wait(&transfer);
        self.modem.record_transfer(direction, payload_bytes);
        transfer
    }

    pub fn metadata(&self, direction: Direction, payload_bytes: u64) -> Transfer {
        self.transfer(direction, payload_bytes.max(1))
    }

    pub fn download(&self, payload_bytes: u64) -> Transfer {
        self.transfer(Direction::Downstream, payload_bytes)
    }

    pub fn upload(&self, payload_bytes: u64) -> Transfer {
        self.transfer(Direction::Upstream, payload_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::modem::DropPolicy;
    use crate::profile::ModemProfile;
    use crate::scheduler::Overhead;

    fn link(latency_ms: u64, jitter_ms: u64) -> (Arc<FakeClock>, Arc<Modem>, Link) {
        let clock = FakeClock::new();
        let modem = Modem::new(
            clock.clone(),
            ModemProfile::V34,
            Overhead::default(),
            DropPolicy::default(),
        );
        modem.connect().unwrap();
        let link = Link::new(
            clock.clone(),
            modem.clone(),
            Duration::from_millis(latency_ms),
            Duration::from_millis(jitter_ms),
            7,
        );
        (clock, modem, link)
    }

    #[test]
    fn latency_is_applied_per_operation() {
        let (clock, _modem, link) = link(50, 0);
        link.begin_operation();
        assert_eq!(clock.now(), Duration::from_millis(50));
        link.begin_operation();
        assert_eq!(clock.now(), Duration::from_millis(100));
    }

    #[test]
    fn jitter_is_bounded_and_deterministic() {
        let (clock_a, _, link_a) = link(0, 10);
        let (clock_b, _, link_b) = link(0, 10);
        let mut deltas_a = Vec::new();
        let mut deltas_b = Vec::new();
        for _ in 0..16 {
            let before_a = clock_a.now();
            let before_b = clock_b.now();
            link_a.begin_operation();
            link_b.begin_operation();
            let a = clock_a.now() - before_a;
            let b = clock_b.now() - before_b;
            assert!(a <= Duration::from_millis(10));
            assert!(b <= Duration::from_millis(10));
            deltas_a.push(a);
            deltas_b.push(b);
        }
        assert_eq!(deltas_a, deltas_b);
    }

    #[test]
    fn transfer_uses_direction_and_records_stats() {
        let (_clock, modem, link) = link(0, 0);
        link.download(100);
        link.upload(50);
        let stats = modem.stats(None, None);
        assert_eq!(stats.bytes_downloaded, 100);
        assert_eq!(stats.bytes_uploaded, 50);
        assert_eq!(stats.operations, 2);
    }
}
