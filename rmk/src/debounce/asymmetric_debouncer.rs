use embassy_time::Instant;

use super::{DebounceState, DebouncerTrait};
use crate::matrix::KeyState;

/// Default press debounce window in milliseconds (immediate eager press).
pub const DEFAULT_PRESS_DEBOUNCE_MS: u16 = 0;

/// Default release debounce window in milliseconds (continuous-inactivity settle).
pub const DEFAULT_RELEASE_DEBOUNCE_MS: u16 = 5;

/// Per-key asymmetric debouncer with configurable press and release settle windows.
///
/// With the default `0 ms` press / `5 ms` release thresholds:
/// - **Press**: the first active sample while logically released emits [`DebounceState::Debounced`]
///   immediately without waiting or dropping short pulses.
/// - **Release**: after the first inactive sample while logically pressed, the key must stay
///   continuously inactive for `release_ms` before emitting [`DebounceState::Debounced`]; any
///   active sample inside that window cancels the pending release.
pub struct AsymmetricDebouncer<const ROW: usize, const COL: usize> {
    started_at: [[Option<u16>; ROW]; COL],
    press_ms: u16,
    release_ms: u16,
}

impl<const ROW: usize, const COL: usize> Default for AsymmetricDebouncer<ROW, COL> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const ROW: usize, const COL: usize> AsymmetricDebouncer<ROW, COL> {
    /// Create an asymmetric debouncer with default thresholds (`0 ms` press, `5 ms` release).
    pub const fn new() -> Self {
        Self::with_thresholds(DEFAULT_PRESS_DEBOUNCE_MS, DEFAULT_RELEASE_DEBOUNCE_MS)
    }

    /// Create an asymmetric debouncer with explicit `press_ms` and `release_ms` settle windows.
    pub const fn with_thresholds(press_ms: u16, release_ms: u16) -> Self {
        Self {
            started_at: [[None; ROW]; COL],
            press_ms,
            release_ms,
        }
    }
}

impl<const ROW: usize, const COL: usize> DebouncerTrait<ROW, COL> for AsymmetricDebouncer<ROW, COL> {
    fn detect_change_with_debounce(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        key_active: bool,
        key_state: &KeyState,
    ) -> DebounceState {
        let slot = &mut self.started_at[col_idx][row_idx];

        // Physical signal matches logical state: cancel any pending opposite transition.
        if key_state.pressed == key_active {
            *slot = None;
            return DebounceState::Ignored;
        }

        let threshold_ms = if key_active { self.press_ms } else { self.release_ms };

        if threshold_ms == 0 {
            *slot = None;
            return DebounceState::Debounced;
        }

        let now = Instant::now().as_millis() as u16;
        match *slot {
            None => {
                *slot = Some(now);
                DebounceState::InProgress
            }
            Some(start) => {
                if now.wrapping_sub(start) >= threshold_ms {
                    *slot = None;
                    DebounceState::Debounced
                } else {
                    DebounceState::InProgress
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use embassy_time::{Duration, MockDriver};

    use super::*;

    #[test]
    fn immediate_press_on_first_active_sample() {
        MockDriver::get().reset();

        let mut debouncer = AsymmetricDebouncer::<2, 2>::new();
        let mut key_state = KeyState::new();

        // Works even at t = 0 ms with zero settle delay.
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, true, &key_state),
            DebounceState::Debounced
        ));
        key_state.toggle_pressed();

        // Subsequent active samples while held are ignored.
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, true, &key_state),
            DebounceState::Ignored
        ));
    }

    #[test]
    fn sub_window_press_is_not_dropped() {
        MockDriver::get().reset();

        let mut debouncer = AsymmetricDebouncer::<1, 1>::new();
        let mut key_state = KeyState::new();

        // 1 ms tap (shorter than the 5 ms release window) still registers on the first active scan.
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, true, &key_state),
            DebounceState::Debounced
        ));
        key_state.toggle_pressed();

        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));
        assert!(key_state.pressed);

        MockDriver::get().advance(Duration::from_millis(4));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));

        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::Debounced
        ));
        key_state.toggle_pressed();
        assert!(!key_state.pressed);
    }

    #[test]
    fn release_emits_after_5ms_continuous_inactivity() {
        MockDriver::get().reset();

        let mut debouncer = AsymmetricDebouncer::<1, 1>::new();
        let mut key_state = KeyState { pressed: true };

        // First inactive sample starts the 5 ms release window at t = 0.
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));

        for _ in 0..4 {
            MockDriver::get().advance(Duration::from_millis(1));
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, false, &key_state),
                DebounceState::InProgress
            ));
        }

        // At +5 ms of continuous inactivity, release fires.
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::Debounced
        ));
        key_state.toggle_pressed();
        assert!(!key_state.pressed);
    }

    #[test]
    fn bounce_inside_release_window_is_suppressed() {
        MockDriver::get().reset();

        let mut debouncer = AsymmetricDebouncer::<1, 1>::new();
        let mut key_state = KeyState::new();

        // Press at t = 0.
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, true, &key_state),
            DebounceState::Debounced
        ));
        key_state.toggle_pressed();

        // Contact chatters open at t = 1 ms.
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));

        // Still open at t = 4 ms (3 ms elapsed < 5 ms).
        MockDriver::get().advance(Duration::from_millis(3));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));

        // Active bounce at t = 5 ms cancels the release window: no release/re-press pair.
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, true, &key_state),
            DebounceState::Ignored
        ));
        assert!(key_state.pressed);

        // Real release begins at t = 6 ms; t = 10 ms (4 ms elapsed) is still in progress.
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));
        MockDriver::get().advance(Duration::from_millis(4));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::InProgress
        ));

        // Full 5 ms continuous inactivity since t = 6 ms completes at t = 11 ms.
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            debouncer.detect_change_with_debounce(0, 0, false, &key_state),
            DebounceState::Debounced
        ));
    }

    #[test]
    fn repeat_cycles_across_scans_and_custom_thresholds() {
        MockDriver::get().reset();
        // Start near u16 wraparound (65_534 ms) to exercise wrapping arithmetic across scans.
        MockDriver::get().advance(Duration::from_millis(65_534));

        let mut debouncer = AsymmetricDebouncer::<1, 2>::new();
        let mut k0 = KeyState::new();
        let mut k1 = KeyState::new();

        for _ in 0..3 {
            // Immediate press on k0; k1 stays idle.
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, true, &k0),
                DebounceState::Debounced
            ));
            k0.toggle_pressed();
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 1, false, &k1),
                DebounceState::Ignored
            ));

            // Press bounce on k0 during the next 2 scans does not emit release.
            MockDriver::get().advance(Duration::from_millis(1));
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, false, &k0),
                DebounceState::InProgress
            ));
            MockDriver::get().advance(Duration::from_millis(1));
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, true, &k0),
                DebounceState::Ignored
            ));

            // Lift k0 and scan across 5 ms to complete release.
            MockDriver::get().advance(Duration::from_millis(1));
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, false, &k0),
                DebounceState::InProgress
            ));
            for _ in 0..4 {
                MockDriver::get().advance(Duration::from_millis(1));
                assert!(matches!(
                    debouncer.detect_change_with_debounce(0, 0, false, &k0),
                    DebounceState::InProgress
                ));
            }
            MockDriver::get().advance(Duration::from_millis(1));
            assert!(matches!(
                debouncer.detect_change_with_debounce(0, 0, false, &k0),
                DebounceState::Debounced
            ));
            k0.toggle_pressed();
            assert!(!k0.pressed);
        }

        // Custom non-zero press threshold also settles cleanly.
        let mut custom = AsymmetricDebouncer::<1, 1>::with_thresholds(2, 4);
        let mut state = KeyState::new();
        assert!(matches!(
            custom.detect_change_with_debounce(0, 0, true, &state),
            DebounceState::InProgress
        ));
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            custom.detect_change_with_debounce(0, 0, true, &state),
            DebounceState::InProgress
        ));
        MockDriver::get().advance(Duration::from_millis(1));
        assert!(matches!(
            custom.detect_change_with_debounce(0, 0, true, &state),
            DebounceState::Debounced
        ));
        state.toggle_pressed();
        assert!(state.pressed);
    }
}
