use crate::clock::Clock;
use crate::profile::{LineRates, ModemProfile};
use crate::scheduler::{Direction, Overhead, Scheduler};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConnectionState {
    Disconnected,
    Dialing,
    Negotiating,
    Connected,
    HangingUp,
    Error,
    Reconnecting,
}

impl fmt::Display for ConnectionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            ConnectionState::Disconnected => "DISCONNECTED",
            ConnectionState::Dialing => "DIALING",
            ConnectionState::Negotiating => "NEGOTIATING",
            ConnectionState::Connected => "CONNECTED",
            ConnectionState::HangingUp => "HANGING_UP",
            ConnectionState::Error => "ERROR",
            ConnectionState::Reconnecting => "RECONNECTING",
        };
        f.write_str(label)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionError {
    Invalid {
        from: ConnectionState,
        to: ConnectionState,
    },
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransitionError::Invalid { from, to } => {
                write!(f, "invalid connection transition {from} -> {to}")
            }
        }
    }
}

impl std::error::Error for TransitionError {}

#[derive(Debug)]
pub struct Session {
    pub id: u64,
    pub profile: ModemProfile,
    pub negotiated: LineRates,
    pub connected_at: Duration,
    pub bytes_downloaded: u64,
    pub bytes_uploaded: u64,
    pub operations: u64,
}

impl Session {
    pub fn duration(&self, now: Duration) -> Duration {
        now.saturating_sub(self.connected_at)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stats {
    pub state: ConnectionState,
    pub profile: String,
    pub negotiated_download_bps: u64,
    pub negotiated_upload_bps: u64,
    pub bytes_downloaded: u64,
    pub bytes_uploaded: u64,
    pub wire_bytes_downloaded: u64,
    pub wire_bytes_uploaded: u64,
    pub operations: u64,
    pub session_duration_ms: u64,
    pub session_count: u64,
    pub dropped_connections: u64,
    pub busy_signals: u64,
    pub reconnects: u64,
    pub observed_download_bps: f64,
    pub observed_upload_bps: f64,
    pub last_error: Option<String>,
    pub mountpoint: Option<String>,
    pub source: Option<String>,
    pub read_only: bool,
    pub strict: bool,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct DropPolicy {
    pub drop_rate: f64,
    pub seed: u64,
    pub enabled: bool,
}

impl Default for DropPolicy {
    fn default() -> Self {
        Self {
            drop_rate: 0.0,
            seed: 0,
            enabled: false,
        }
    }
}

#[derive(Debug, Clone)]
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[derive(Debug)]
struct ModemState {
    state: ConnectionState,
    profile: ModemProfile,
    current: Option<Session>,
    next_session_id: u64,
    session_count: u64,
    dropped_connections: u64,
    busy_signals: u64,
    reconnects: u64,
    last_error: Option<String>,
    rng: XorShift64,
    drop_policy: DropPolicy,
}

/// Owns the connection lifecycle and its aggregate transfer accounting.
pub struct Modem {
    clock: Arc<dyn Clock>,
    scheduler: Arc<Scheduler>,
    state: Mutex<ModemState>,
}

impl Modem {
    pub fn new(
        clock: Arc<dyn Clock>,
        profile: ModemProfile,
        overhead: Overhead,
        drop_policy: DropPolicy,
    ) -> Arc<Self> {
        let rates = profile.rates();
        Arc::new(Self {
            scheduler: Arc::new(Scheduler::new(clock.clone(), rates, overhead)),
            clock,
            state: Mutex::new(ModemState {
                state: ConnectionState::Disconnected,
                profile,
                current: None,
                next_session_id: 1,
                session_count: 0,
                dropped_connections: 0,
                busy_signals: 0,
                reconnects: 0,
                last_error: None,
                rng: XorShift64::new(drop_policy.seed),
                drop_policy,
            }),
        })
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    pub fn scheduler(&self) -> Arc<Scheduler> {
        self.scheduler.clone()
    }

    pub fn state(&self) -> ConnectionState {
        self.state.lock().unwrap().state
    }

    pub fn profile(&self) -> ModemProfile {
        self.state.lock().unwrap().profile
    }

    pub fn transition(&self, to: ConnectionState) -> Result<(), TransitionError> {
        let mut state = self.state.lock().unwrap();
        let from = state.state;
        if !valid_transition(from, to) {
            return Err(TransitionError::Invalid { from, to });
        }
        state.state = to;
        Ok(())
    }

    pub fn set_profile(&self, profile: ModemProfile) {
        let mut state = self.state.lock().unwrap();
        state.profile = profile;
        drop(state);
        self.scheduler.set_rates(profile.rates());
    }

    pub fn connect(&self) -> Result<Session, String> {
        self.transition(ConnectionState::Dialing)
            .map_err(|e| e.to_string())?;
        let (session, result) = {
            let mut state = self.state.lock().unwrap();
            let should_drop = state.drop_policy.enabled
                && state.drop_policy.drop_rate > 0.0
                && state.rng.unit() < state.drop_policy.drop_rate;
            if should_drop {
                state.busy_signals += 1;
                state.state = ConnectionState::Error;
                state.last_error = Some("simulated busy signal".to_string());
                (None, Err("simulated busy signal".to_string()))
            } else {
                state.state = ConnectionState::Negotiating;
                let id = state.next_session_id;
                state.next_session_id += 1;
                let session = Session {
                    id,
                    profile: state.profile,
                    negotiated: state.profile.rates(),
                    connected_at: self.clock.now(),
                    bytes_downloaded: 0,
                    bytes_uploaded: 0,
                    operations: 0,
                };
                state.current = Some(Session {
                    id: session.id,
                    profile: session.profile,
                    negotiated: session.negotiated,
                    connected_at: session.connected_at,
                    bytes_downloaded: 0,
                    bytes_uploaded: 0,
                    operations: 0,
                });
                state.session_count += 1;
                state.state = ConnectionState::Connected;
                state.last_error = None;
                (Some(session), Ok(()))
            }
        };
        if let Some(session) = session {
            self.scheduler.reset();
            Ok(session)
        } else {
            result.map(|_| unreachable!())
        }
    }

    pub fn disconnect(&self, error: Option<String>) -> Result<(), TransitionError> {
        let mut state = self.state.lock().unwrap();
        if state.state == ConnectionState::Disconnected {
            return Ok(());
        }
        if state.state != ConnectionState::HangingUp {
            state.state = ConnectionState::HangingUp;
        }
        state.state = match error {
            Some(message) => {
                state.dropped_connections += 1;
                state.last_error = Some(message);
                ConnectionState::Error
            }
            None => ConnectionState::Disconnected,
        };
        state.current = None;
        Ok(())
    }

    pub fn begin_reconnect(&self) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap();
            if state.state == ConnectionState::Connected {
                return Ok(());
            }
            if !matches!(
                state.state,
                ConnectionState::Disconnected | ConnectionState::Error
            ) {
                return Err(format!("cannot reconnect while {}", state.state));
            }
            state.state = ConnectionState::Reconnecting;
            state.reconnects += 1;
        }
        self.connect().map(|_| ())
    }

    pub fn record_transfer(&self, direction: Direction, payload: u64) {
        let mut state = self.state.lock().unwrap();
        if let Some(session) = state.current.as_mut() {
            match direction {
                Direction::Downstream => session.bytes_downloaded += payload,
                Direction::Upstream => session.bytes_uploaded += payload,
            }
            session.operations += 1;
        }
    }

    pub fn account_drop(&self) {
        let mut state = self.state.lock().unwrap();
        state.dropped_connections += 1;
        state.last_error = Some("simulated line drop".to_string());
    }

    pub fn negotiated_rates(&self) -> LineRates {
        let state = self.state.lock().unwrap();
        state
            .current
            .as_ref()
            .map(|session| session.negotiated)
            .unwrap_or_else(|| state.profile.rates())
    }

    pub fn stats(&self, mountpoint: Option<String>, source: Option<String>) -> Stats {
        let state = self.state.lock().unwrap();
        let now = self.clock.now();
        let duration = state
            .current
            .as_ref()
            .map(|session| session.duration(now))
            .unwrap_or(Duration::ZERO);
        let seconds = duration.as_secs_f64();
        let (down_bytes, down_wire, _) = self.scheduler.totals(Direction::Downstream);
        let (up_bytes, up_wire, _) = self.scheduler.totals(Direction::Upstream);
        let _ = (down_bytes, up_bytes);
        Stats {
            state: state.state,
            profile: state.profile.name().to_string(),
            negotiated_download_bps: state
                .current
                .as_ref()
                .map(|s| s.negotiated.download_bps)
                .unwrap_or(0),
            negotiated_upload_bps: state
                .current
                .as_ref()
                .map(|s| s.negotiated.upload_bps)
                .unwrap_or(0),
            bytes_downloaded: state
                .current
                .as_ref()
                .map(|s| s.bytes_downloaded)
                .unwrap_or(0),
            bytes_uploaded: state
                .current
                .as_ref()
                .map(|s| s.bytes_uploaded)
                .unwrap_or(0),
            wire_bytes_downloaded: down_wire,
            wire_bytes_uploaded: up_wire,
            operations: state.current.as_ref().map(|s| s.operations).unwrap_or(0),
            session_duration_ms: duration.as_millis() as u64,
            session_count: state.session_count,
            dropped_connections: state.dropped_connections,
            busy_signals: state.busy_signals,
            reconnects: state.reconnects,
            observed_download_bps: if seconds > 0.0 {
                state
                    .current
                    .as_ref()
                    .map(|s| s.bytes_downloaded as f64 * 8.0 / seconds)
                    .unwrap_or(0.0)
            } else {
                0.0
            },
            observed_upload_bps: if seconds > 0.0 {
                state
                    .current
                    .as_ref()
                    .map(|s| s.bytes_uploaded as f64 * 8.0 / seconds)
                    .unwrap_or(0.0)
            } else {
                0.0
            },
            last_error: state.last_error.clone(),
            mountpoint,
            source,
            read_only: false,
            strict: false,
        }
    }
}

pub fn valid_transition(from: ConnectionState, to: ConnectionState) -> bool {
    use ConnectionState::*;
    if from == to {
        return true;
    }
    matches!(
        (from, to),
        (Disconnected, Dialing)
            | (Disconnected, Reconnecting)
            | (Dialing, Negotiating)
            | (Dialing, Error)
            | (Dialing, HangingUp)
            | (Negotiating, Connected)
            | (Negotiating, Error)
            | (Negotiating, HangingUp)
            | (Connected, HangingUp)
            | (Connected, Error)
            | (HangingUp, Disconnected)
            | (HangingUp, Error)
            | (Error, Disconnected)
            | (Error, Reconnecting)
            | (Reconnecting, Dialing)
            | (Reconnecting, Error)
    )
}

pub fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    fn modem(clock: Arc<FakeClock>) -> Arc<Modem> {
        Modem::new(
            clock,
            ModemProfile::V90,
            Overhead::default(),
            DropPolicy::default(),
        )
    }

    #[test]
    fn state_machine_rejects_shortcuts() {
        assert!(valid_transition(
            ConnectionState::Disconnected,
            ConnectionState::Dialing
        ));
        assert!(valid_transition(
            ConnectionState::Dialing,
            ConnectionState::Negotiating
        ));
        assert!(!valid_transition(
            ConnectionState::Disconnected,
            ConnectionState::Connected
        ));
        assert!(!valid_transition(
            ConnectionState::Connected,
            ConnectionState::Dialing
        ));
    }

    #[test]
    fn connect_tracks_session_and_duration() {
        let clock = FakeClock::new();
        let modem = modem(clock.clone());
        let session = modem.connect().unwrap();
        assert_eq!(session.negotiated.download_bps, 56_000);
        clock.advance(Duration::from_secs(90));
        let stats = modem.stats(None, None);
        assert_eq!(stats.state, ConnectionState::Connected);
        assert_eq!(stats.session_duration_ms, 90_000);
        assert_eq!(stats.session_count, 1);
    }

    #[test]
    fn deterministic_busy_signal_uses_seed() {
        let clock = FakeClock::new();
        let policy = DropPolicy {
            drop_rate: 1.0,
            seed: 42,
            enabled: true,
        };
        let modem = Modem::new(clock, ModemProfile::V34, Overhead::default(), policy);
        let result = modem.connect();
        assert!(result.is_err());
        assert_eq!(modem.state(), ConnectionState::Error);
        let stats = modem.stats(None, None);
        assert_eq!(stats.busy_signals, 1);
        assert_eq!(stats.dropped_connections, 0);
        assert_eq!(stats.last_error.as_deref(), Some("simulated busy signal"));
    }

    #[test]
    fn transfer_accounting_updates_session() {
        let clock = FakeClock::new();
        let modem = modem(clock.clone());
        modem.connect().unwrap();
        modem.record_transfer(Direction::Downstream, 100);
        modem.record_transfer(Direction::Upstream, 40);
        clock.advance(Duration::from_secs(1));
        let stats = modem.stats(None, None);
        assert_eq!(stats.bytes_downloaded, 100);
        assert_eq!(stats.bytes_uploaded, 40);
        assert_eq!(stats.operations, 2);
        assert!((stats.observed_download_bps - 800.0).abs() < f64::EPSILON);
    }

    #[test]
    fn disconnect_returns_to_disconnected_and_clears_session() {
        let clock = FakeClock::new();
        let modem = modem(clock);
        modem.connect().unwrap();
        modem.disconnect(None).unwrap();
        assert_eq!(modem.state(), ConnectionState::Disconnected);
        assert_eq!(modem.stats(None, None).session_duration_ms, 0);
    }

    #[test]
    fn reconnect_is_counted() {
        let clock = FakeClock::new();
        let modem = modem(clock);
        modem.connect().unwrap();
        modem.disconnect(Some("carrier lost".into())).unwrap();
        modem.begin_reconnect().unwrap();
        let stats = modem.stats(None, None);
        assert_eq!(stats.reconnects, 1);
        assert_eq!(stats.state, ConnectionState::Connected);
        assert_eq!(stats.dropped_connections, 1);
    }
}
