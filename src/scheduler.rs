use crate::clock::Clock;
use crate::profile::LineRates;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Downstream,
    Upstream,
}

impl Direction {
    fn index(self) -> usize {
        match self {
            Direction::Downstream => 0,
            Direction::Upstream => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Direction::Downstream => "downstream",
            Direction::Upstream => "upstream",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Overhead {
    pub enabled: bool,
    pub bytes_per_operation: u64,
    pub framing_ppm: u32,
}

impl Overhead {
    pub fn wire_bytes(&self, payload: u64) -> u64 {
        if !self.enabled {
            return payload;
        }
        let framing = payload.saturating_mul(self.framing_ppm as u64) / 1_000_000;
        payload
            .saturating_add(self.bytes_per_operation)
            .saturating_add(framing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transfer {
    pub payload_bytes: u64,
    pub wire_bytes: u64,
    pub queued_at: Duration,
    pub completed_at: Duration,
}

impl Transfer {
    pub fn service_time(&self) -> Duration {
        self.completed_at.saturating_sub(self.queued_at)
    }
}

#[derive(Debug, Clone, Copy)]
struct DirectionState {
    next_free: Duration,
    bytes: u64,
    wire_bytes: u64,
    operations: u64,
}

impl Default for DirectionState {
    fn default() -> Self {
        Self {
            next_free: Duration::ZERO,
            bytes: 0,
            wire_bytes: 0,
            operations: 0,
        }
    }
}

#[derive(Debug)]
struct SchedulerState {
    rates: LineRates,
    overhead: Overhead,
    directions: [DirectionState; 2],
}

/// A work-conserving virtual-time scheduler.
///
/// Each caller atomically reserves the next slice of the shared link and sleeps
/// only until its own reservation completes. Concurrent transfers therefore
/// share the configured rate instead of each receiving a private allowance.
pub struct Scheduler {
    clock: Arc<dyn Clock>,
    state: Mutex<SchedulerState>,
}

impl Scheduler {
    pub fn new(clock: Arc<dyn Clock>, rates: LineRates, overhead: Overhead) -> Self {
        Self {
            clock,
            state: Mutex::new(SchedulerState {
                rates,
                overhead,
                directions: [DirectionState::default(), DirectionState::default()],
            }),
        }
    }

    pub fn rates(&self) -> LineRates {
        self.state.lock().unwrap().rates
    }

    pub fn set_rates(&self, rates: LineRates) {
        let mut state = self.state.lock().unwrap();
        let now = self.clock.now();
        for direction in &mut state.directions {
            direction.next_free = direction.next_free.max(now);
        }
        state.rates = rates;
    }

    pub fn reset(&self) {
        let mut state = self.state.lock().unwrap();
        let now = self.clock.now();
        state.directions = [DirectionState::default(), DirectionState::default()];
        for direction in &mut state.directions {
            direction.next_free = now;
        }
    }

    pub fn reserve(&self, direction: Direction, payload_bytes: u64) -> Transfer {
        let mut state = self.state.lock().unwrap();
        let now = self.clock.now();
        let rate = match direction {
            Direction::Downstream => state.rates.download_bps,
            Direction::Upstream => state.rates.upload_bps,
        };
        let wire_bytes = state.overhead.wire_bytes(payload_bytes);
        let slot = &mut state.directions[direction.index()];
        let start = slot.next_free.max(now);
        let finish = start + wire_duration(wire_bytes, rate);
        slot.next_free = finish;
        slot.bytes = slot.bytes.saturating_add(payload_bytes);
        slot.wire_bytes = slot.wire_bytes.saturating_add(wire_bytes);
        slot.operations = slot.operations.saturating_add(1);
        Transfer {
            payload_bytes,
            wire_bytes,
            queued_at: start,
            completed_at: finish,
        }
    }

    pub fn wait(&self, transfer: &Transfer) {
        self.clock.sleep_until(transfer.completed_at);
    }

    pub fn charge(&self, direction: Direction, payload_bytes: u64) -> Transfer {
        let transfer = self.reserve(direction, payload_bytes);
        self.wait(&transfer);
        transfer
    }

    pub fn totals(&self, direction: Direction) -> (u64, u64, u64) {
        let state = self.state.lock().unwrap();
        let slot = state.directions[direction.index()];
        (slot.bytes, slot.wire_bytes, slot.operations)
    }

    pub fn pending_until(&self, direction: Direction) -> Duration {
        let state = self.state.lock().unwrap();
        state.directions[direction.index()].next_free
    }
}

pub fn wire_duration(bytes: u64, bits_per_second: u64) -> Duration {
    if bytes == 0 || bits_per_second == 0 {
        return Duration::ZERO;
    }
    let bits = (bytes as u128).saturating_mul(8);
    let nanos = bits.saturating_mul(1_000_000_000) / bits_per_second as u128;
    Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
}

pub fn human_rate(bits_per_second: u64) -> String {
    if bits_per_second >= 1_000_000 {
        format!("{:.2} Mbit/s", bits_per_second as f64 / 1_000_000.0)
    } else if bits_per_second >= 1_000 {
        format!("{:.1} kbit/s", bits_per_second as f64 / 1_000.0)
    } else {
        format!("{bits_per_second} bit/s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    fn rates(down: u64, up: u64) -> LineRates {
        LineRates {
            download_bps: down,
            upload_bps: up,
        }
    }

    #[test]
    fn wire_time_uses_line_rate() {
        assert_eq!(wire_duration(300, 2_400), Duration::from_secs(1));
        assert_eq!(wire_duration(1, 8), Duration::from_secs(1));
        assert_eq!(wire_duration(0, 8), Duration::ZERO);
    }

    #[test]
    fn single_transfer_takes_expected_time() {
        let clock = FakeClock::new();
        let scheduler = Scheduler::new(clock.clone(), rates(8_000, 8_000), Overhead::default());
        let transfer = scheduler.charge(Direction::Downstream, 1_000);
        assert_eq!(clock.now(), Duration::from_secs(1));
        assert_eq!(transfer.queued_at, Duration::ZERO);
        assert_eq!(transfer.completed_at, Duration::from_secs(1));
    }

    #[test]
    fn directions_have_independent_virtual_time() {
        let clock = FakeClock::new();
        let scheduler = Scheduler::new(clock.clone(), rates(8_000, 8_000), Overhead::default());
        let down = scheduler.reserve(Direction::Downstream, 1_000);
        let up = scheduler.reserve(Direction::Upstream, 1_000);
        assert_eq!(down.queued_at, Duration::ZERO);
        assert_eq!(up.queued_at, Duration::ZERO);
        assert_eq!(down.completed_at, Duration::from_secs(1));
        assert_eq!(up.completed_at, Duration::from_secs(1));
        scheduler.wait(&down);
        scheduler.wait(&up);
        assert_eq!(clock.now(), Duration::from_secs(1));
    }

    #[test]
    fn concurrent_same_direction_share_bandwidth() {
        let clock = FakeClock::new();
        let scheduler = Arc::new(Scheduler::new(
            clock.clone(),
            rates(8_000, 8_000),
            Overhead::default(),
        ));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let scheduler = scheduler.clone();
            handles.push(std::thread::spawn(move || {
                scheduler.charge(Direction::Downstream, 1_000);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(clock.now(), Duration::from_secs(4));
        let (payload, wire, ops) = scheduler.totals(Direction::Downstream);
        assert_eq!(payload, 4_000);
        assert_eq!(wire, 4_000);
        assert_eq!(ops, 4);
    }

    #[test]
    fn protocol_overhead_is_charged_to_the_link() {
        let clock = FakeClock::new();
        let overhead = Overhead {
            enabled: true,
            bytes_per_operation: 40,
            framing_ppm: 10_000,
        };
        let scheduler = Scheduler::new(clock.clone(), rates(8_000, 8_000), overhead);
        let transfer = scheduler.charge(Direction::Upstream, 1_000);
        assert_eq!(transfer.wire_bytes, 1_050);
        assert_eq!(clock.now(), Duration::from_millis(1_050));
    }

    #[test]
    fn rate_change_does_not_move_reserved_work_backwards() {
        let clock = FakeClock::new();
        let scheduler = Scheduler::new(clock.clone(), rates(8_000, 8_000), Overhead::default());
        scheduler.charge(Direction::Downstream, 1_000);
        scheduler.set_rates(rates(1_000, 1_000));
        scheduler.charge(Direction::Downstream, 100);
        assert!(clock.now() >= Duration::from_secs(1));
    }
}
