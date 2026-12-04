pub mod audio;
pub mod bench;
pub mod clock;
pub mod config;
pub mod control;
pub mod fs;
pub mod link;
pub mod modem;
pub mod mount;
pub mod profile;
pub mod scheduler;

pub use clock::{Clock, FakeClock, SystemClock};
pub use config::Config;
pub use modem::{ConnectionState, Modem, Stats};
pub use profile::ModemProfile;
pub use scheduler::{Direction, Scheduler};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const TAGLINE: &str = "Storage at the speed of yesterday.";
