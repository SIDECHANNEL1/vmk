use embassy_nrf::Peri;
use embassy_nrf::peripherals::WDT;
use embassy_nrf::wdt::{self, WatchdogHandle};
use embassy_time::Duration;

use super::{WatchdogFeed, WatchdogRunner};

/// Watchdog timeout, in 32768 Hz ticks: 5 s. The owner's ZMK build uses
/// `CONFIG_VMK_WATCHDOG_TIMEOUT_MS=5000`, so a hang recovers in the same time.
const TIMEOUT_TICKS: u32 = 163_840; // 5s at 32768 Hz

/// Feed interval: 2 s, which leaves 3 s of margin for a flash write or a long
/// BLE exchange before the timeout would fire.
const FEED_INTERVAL: Duration = Duration::from_secs(2);

// core::assert, not the plain macro: under the defmt feature the bare `assert!` resolves to
// defmt's macro, whose panic path is not const, so this guard failed to compile for the target.
const _: () = ::core::assert!(TIMEOUT_TICKS / 32_768 > FEED_INTERVAL.as_secs() as u32);

/// nRF52 watchdog wrapper around a single [`WatchdogHandle`].
///
/// Create via [`embassy_nrf::wdt::Watchdog::try_new`] with `N = 1`,
/// then pass the returned handle here.
pub struct Nrf52Watchdog {
    handle: WatchdogHandle,
}

impl Nrf52Watchdog {
    pub fn new(handle: WatchdogHandle) -> Self {
        Self { handle }
    }

    pub fn default_runner(wdt: Peri<'static, WDT>) -> WatchdogRunner<Self> {
        let mut config = wdt::Config::default();
        config.timeout_ticks = TIMEOUT_TICKS;
        config.action_during_debug_halt = wdt::HaltConfig::Pause;
        config.action_during_sleep = wdt::SleepConfig::Run;
        // `let else`, not `expect`: the error is the WDT peripheral, and formatting it pulls in `core::fmt`.
        let Ok((_driver, [handle])) = wdt::Watchdog::try_new(wdt, config) else {
            panic!("WDT already active");
        };
        WatchdogRunner::new(Self::new(handle), FEED_INTERVAL)
    }
}

impl WatchdogFeed for Nrf52Watchdog {
    fn feed(&mut self) {
        self.handle.feed();
    }
}
