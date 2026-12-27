//! The abstracted driver layer of the split keyboard.
//!
use core::cell::Cell;

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use futures::FutureExt;
use rmk_types::battery::BatteryStatus;
#[cfg(feature = "rynk")]
use rmk_types::protocol::rynk::PeripheralStatus;

use super::{PeripheralMatrixConfig, SplitMessage};
#[cfg(feature = "dfu_split")]
use crate::event::DfuCmdEvent;
use crate::event::{
    BatteryStatusEvent, KeyboardEvent, KeyboardEventSource, PeripheralBatteryEvent, PeripheralConnectedEvent,
    SubscribableEvent, publish_event, publish_event_async,
};

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(crate) enum SplitDriverError {
    SerialError,
    EmptyMessage,
    DeserializeError,
    SerializeError,
    BleError(u8),
    Disconnected,
}

/// Split message reader from other split devices
pub(crate) trait SplitReader {
    async fn read(&mut self) -> Result<SplitMessage, SplitDriverError>;
}

/// Split message writer to other split devices
pub(crate) trait SplitWriter {
    async fn write(&mut self, message: &SplitMessage) -> Result<usize, SplitDriverError>;
}

/// Live per-peripheral status. Latched here in the transport-agnostic split
/// layer so host services can read a current snapshot at any time, even when
/// no host session was active when the change happened. Peripherals without
/// battery reporting stay `Unavailable`.
#[derive(Copy, Clone, PartialEq, Eq)]
struct PeripheralSlot {
    connected: bool,
    battery: BatteryStatus,
}

static PERIPHERAL_SLOTS: BlockingMutex<crate::RawMutex, Cell<[PeripheralSlot; crate::NUM_SPLIT_PERIPHERALS]>> =
    BlockingMutex::new(Cell::new(
        [PeripheralSlot {
            connected: false,
            battery: BatteryStatus::Unavailable,
        }; crate::NUM_SPLIT_PERIPHERALS],
    ));

/// Read-modify-write peripheral `id`'s slot. Returns `false` when `id` is out
/// of range or the slot didn't change, so callers skip publishing.
fn update_slot(id: usize, f: impl FnOnce(&mut PeripheralSlot)) -> bool {
    PERIPHERAL_SLOTS.lock(|slots| {
        let mut all = slots.get();
        let Some(slot) = all.get_mut(id) else {
            return false;
        };
        let prev = *slot;
        f(slot);
        if *slot == prev {
            return false;
        }
        slots.set(all);
        true
    })
}

/// Latch peripheral `id`'s connected state and broadcast the change.
pub(crate) fn set_peripheral_connected(id: usize, connected: bool) {
    if update_slot(id, |s| s.connected = connected) {
        publish_event(PeripheralConnectedEvent { id, connected });
    }
}

/// Latch peripheral `id`'s battery status and broadcast the change.
pub(crate) fn set_peripheral_battery(id: usize, battery: BatteryStatus) {
    if update_slot(id, |s| s.battery = battery) {
        publish_event(PeripheralBatteryEvent {
            id,
            state: BatteryStatusEvent(battery),
        });
    }
}

/// Latest battery status reported by peripheral `id`.
pub(crate) fn current_peripheral_battery_status(id: usize) -> Option<BatteryStatus> {
    PERIPHERAL_SLOTS.lock(|slots| slots.get().get(id).map(|slot| slot.battery))
}

/// Latest snapshot for peripheral `id`, or `None` when `id` is out of range.
#[cfg(feature = "rynk")]
pub(crate) fn current_peripheral_status(id: usize) -> Option<PeripheralStatus> {
    PERIPHERAL_SLOTS.lock(|slots| {
        slots.get().get(id).map(|s| PeripheralStatus {
            connected: s.connected,
            battery: s.battery,
        })
    })
}

/// Maximum number of matrix positions tracked per peripheral (covers RMK's 240-key ceiling).
const MAX_PERIPHERAL_MATRIX_KEYS: usize = 256;
const PERIPHERAL_KEY_WORDS: usize = MAX_PERIPHERAL_MATRIX_KEYS / 64;
const MAX_PERIPHERAL_EXTRA_SOURCES: usize = 4;

/// Active pressed inputs received from one split peripheral, tracked on the
/// central so a link drop releases only positions that were actually held.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PeripheralKeyState {
    matrix_pressed: [u64; PERIPHERAL_KEY_WORDS],
    extra_pressed: [Option<KeyboardEventSource>; MAX_PERIPHERAL_EXTRA_SOURCES],
}

impl PeripheralKeyState {
    pub(crate) const fn new() -> Self {
        Self {
            matrix_pressed: [0; PERIPHERAL_KEY_WORDS],
            extra_pressed: [None; MAX_PERIPHERAL_EXTRA_SOURCES],
        }
    }

    /// Validate `event`, record pressed tracking (for presses) or verify active
    /// tracking without clearing yet (for releases), and map peripheral-local
    /// matrix coordinates into central global coordinates.
    ///
    /// Release tracking stays set until [`Self::complete_release`] is called
    /// after event publication finishes, so a cancelled publish still releases
    /// the key during disconnect cleanup.
    pub(crate) fn prepare_and_map(
        &mut self,
        config: PeripheralMatrixConfig,
        event: KeyboardEvent,
    ) -> Option<KeyboardEvent> {
        match event.source {
            KeyboardEventSource::Key(key_pos) => {
                if key_pos.row >= config.rows || key_pos.col >= config.cols {
                    return None;
                }
                let bit_index = usize::from(key_pos.row) * usize::from(config.cols) + usize::from(key_pos.col);
                let word = self.matrix_pressed.get_mut(bit_index / 64)?;
                let mask = 1u64 << (bit_index % 64);
                let mapped = KeyboardEvent::key(
                    key_pos.row + config.row_offset,
                    key_pos.col + config.col_offset,
                    event.pressed,
                );
                if event.pressed {
                    *word |= mask;
                    Some(mapped)
                } else {
                    (*word & mask != 0).then_some(mapped)
                }
            }
            source => {
                if event.pressed {
                    if self.extra_pressed.contains(&Some(source)) {
                        Some(event)
                    } else if let Some(slot) = self.extra_pressed.iter_mut().find(|slot| slot.is_none()) {
                        *slot = Some(source);
                        Some(event)
                    } else {
                        None
                    }
                } else {
                    self.extra_pressed.contains(&Some(source)).then_some(event)
                }
            }
        }
    }

    /// Clear pressed tracking for a release event after it has been published.
    pub(crate) fn complete_release(&mut self, config: PeripheralMatrixConfig, event: KeyboardEvent) {
        if event.pressed {
            return;
        }
        match event.source {
            KeyboardEventSource::Key(key_pos) => {
                if key_pos.row >= config.rows || key_pos.col >= config.cols {
                    return;
                }
                let bit_index = usize::from(key_pos.row) * usize::from(config.cols) + usize::from(key_pos.col);
                if let Some(word) = self.matrix_pressed.get_mut(bit_index / 64) {
                    *word &= !(1u64 << (bit_index % 64));
                }
            }
            source => {
                if let Some(slot) = self.extra_pressed.iter_mut().find(|slot| **slot == Some(source)) {
                    *slot = None;
                }
            }
        }
    }

    /// Yield synthetic release events for every active input tracked in `self`.
    pub(crate) fn into_releases(self, config: PeripheralMatrixConfig) -> impl Iterator<Item = KeyboardEvent> {
        let cols = usize::from(config.cols);
        let total = (usize::from(config.rows) * cols).min(MAX_PERIPHERAL_MATRIX_KEYS);
        let matrix_releases = (0..total).filter_map(move |bit_index| {
            let mask = 1u64 << (bit_index % 64);
            if self.matrix_pressed[bit_index / 64] & mask != 0 {
                let row = (bit_index / cols) as u8;
                let col = (bit_index % cols) as u8;
                Some(KeyboardEvent::key(
                    row + config.row_offset,
                    col + config.col_offset,
                    false,
                ))
            } else {
                None
            }
        });
        let extra_releases = self
            .extra_pressed
            .into_iter()
            .flatten()
            .map(|source| KeyboardEvent { pressed: false, source });
        matrix_releases.chain(extra_releases)
    }
}

static PERIPHERAL_KEYS: BlockingMutex<crate::RawMutex, Cell<[PeripheralKeyState; crate::NUM_SPLIT_PERIPHERALS]>> =
    BlockingMutex::new(Cell::new([PeripheralKeyState::new(); crate::NUM_SPLIT_PERIPHERALS]));

fn prepare_peripheral_key(id: usize, config: PeripheralMatrixConfig, event: KeyboardEvent) -> Option<KeyboardEvent> {
    PERIPHERAL_KEYS.lock(|keys| {
        let mut all = keys.get();
        let slot = all.get_mut(id)?;
        let mapped = slot.prepare_and_map(config, event);
        keys.set(all);
        mapped
    })
}

fn complete_peripheral_key_release(id: usize, config: PeripheralMatrixConfig, event: KeyboardEvent) {
    PERIPHERAL_KEYS.lock(|keys| {
        let mut all = keys.get();
        if let Some(slot) = all.get_mut(id) {
            slot.complete_release(config, event);
            keys.set(all);
        }
    });
}

pub(crate) fn take_peripheral_key_state(id: usize) -> PeripheralKeyState {
    PERIPHERAL_KEYS.lock(|keys| {
        let mut all = keys.get();
        let Some(slot) = all.get_mut(id) else {
            return PeripheralKeyState::new();
        };
        let taken = core::mem::take(slot);
        keys.set(all);
        taken
    })
}

/// Clear tracked pressed state for peripheral `id` and publish synthetic
/// release events for any keys or inputs still held when its connection ended.
pub(crate) async fn release_peripheral_keys(id: usize, matrix_config: PeripheralMatrixConfig) {
    let state = take_peripheral_key_state(id);
    for event in state.into_releases(matrix_config) {
        publish_event_async(event).await;
    }
}

#[cfg(test)]
mod tests {
    use rmk_types::battery::ChargeState;

    use super::{current_peripheral_battery_status, set_peripheral_battery};
    use crate::event::{PeripheralBatteryEvent, SubscribableEvent};
    use crate::split::SplitMessage;

    #[test]
    fn caches_latest_peripheral_battery_status() {
        let mut subscriber = PeripheralBatteryEvent::subscriber();
        let status = rmk_types::battery::BatteryStatus::Available {
            charge_state: ChargeState::Discharging,
            level: Some(73),
        };

        set_peripheral_battery(0, status);

        assert_eq!(current_peripheral_battery_status(0), Some(status));
        assert_eq!(current_peripheral_battery_status(crate::NUM_SPLIT_PERIPHERALS), None);
        let event = subscriber.try_next_message_pure().unwrap();
        assert_eq!(event.id, 0);
        assert_eq!(event.state.0, status);
    }

    // Battery reporting must remain available on serial and other non-BLE split links.
    #[test]
    fn battery_status_round_trips_through_split_message() {
        let status = rmk_types::battery::BatteryStatus::Available {
            charge_state: ChargeState::Charging,
            level: None,
        };
        let mut buffer = [0; crate::split::SPLIT_MESSAGE_MAX_SIZE];
        let encoded = postcard::to_slice(&SplitMessage::BatteryStatus(status.into()), &mut buffer).unwrap();
        let decoded: SplitMessage = postcard::from_bytes(encoded).unwrap();
        assert!(matches!(decoded, SplitMessage::BatteryStatus(event) if event.0 == status));
    }

    #[test]
    fn disconnect_release_set_maps_held_positions_and_ignores_unpressed() {
        use crate::event::KeyboardEvent;
        use crate::input_device::rotary_encoder::Direction;
        use crate::split::PeripheralMatrixConfig;

        // Cornix LP right half: 4x7 local matrix mapped to global cols 7..=13.
        let cornix_right = PeripheralMatrixConfig {
            rows: 4,
            cols: 7,
            row_offset: 0,
            col_offset: 7,
        };
        let mut state = super::PeripheralKeyState::new();

        // Out-of-bounds local coordinates and unmatched releases are ignored.
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(4, 0, true)),
            None
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(0, 7, true)),
            None
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(0, 0, false)),
            None
        );

        // Press four keys and one rotary detent; release one key normally before disconnect.
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(1, 0, true)),
            Some(KeyboardEvent::key(1, 7, true))
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(2, 6, true)),
            Some(KeyboardEvent::key(2, 13, true))
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(3, 4, true)),
            Some(KeyboardEvent::key(3, 11, true))
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(3, 5, true)),
            Some(KeyboardEvent::key(3, 12, true))
        );
        assert_eq!(
            state.prepare_and_map(
                cornix_right,
                KeyboardEvent::rotary_encoder(1, Direction::Clockwise, true)
            ),
            Some(KeyboardEvent::rotary_encoder(1, Direction::Clockwise, true))
        );
        let release_1_0 = KeyboardEvent::key(1, 0, false);
        assert_eq!(
            state.prepare_and_map(cornix_right, release_1_0),
            Some(KeyboardEvent::key(1, 7, false))
        );
        // Before `complete_release`, disconnect cleanup still retains `(1, 0)`.
        assert!(
            state
                .into_releases(cornix_right)
                .any(|ev| ev == KeyboardEvent::key(1, 7, false))
        );
        state.complete_release(cornix_right, release_1_0);
        // Duplicate release after completion is suppressed.
        assert_eq!(state.prepare_and_map(cornix_right, release_1_0), None);

        let releases: std::vec::Vec<_> = core::mem::take(&mut state).into_releases(cornix_right).collect();
        assert_eq!(
            releases,
            std::vec![
                KeyboardEvent::key(2, 13, false),
                KeyboardEvent::key(3, 11, false),
                KeyboardEvent::key(3, 12, false),
                KeyboardEvent::rotary_encoder(1, Direction::Clockwise, false),
            ]
        );

        // State is now clear: a second drain is empty, a late release after reconnect
        // is ignored, and a new press works normally.
        assert!(state.into_releases(cornix_right).next().is_none());
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(3, 5, false)),
            None
        );
        assert_eq!(
            state.prepare_and_map(cornix_right, KeyboardEvent::key(3, 5, true)),
            Some(KeyboardEvent::key(3, 12, true))
        );
    }

    #[test]
    fn extra_source_tracking_rejects_overflow_press_until_a_slot_frees() {
        use crate::event::KeyboardEvent;
        use crate::split::PeripheralMatrixConfig;

        let config = PeripheralMatrixConfig {
            rows: 4,
            cols: 7,
            row_offset: 0,
            col_offset: 7,
        };
        let mut state = super::PeripheralKeyState::new();

        for id in 0..super::MAX_PERIPHERAL_EXTRA_SOURCES as u8 {
            let press = KeyboardEvent::virtual_key(id, true);
            assert_eq!(state.prepare_and_map(config, press), Some(press));
        }
        // Re-pressing an already-tracked extra source succeeds without taking a new slot.
        let repeat = KeyboardEvent::virtual_key(2, true);
        assert_eq!(state.prepare_and_map(config, repeat), Some(repeat));

        // Fifth distinct non-matrix press is rejected before forwarding so it cannot stick.
        let overflow_id = super::MAX_PERIPHERAL_EXTRA_SOURCES as u8;
        assert_eq!(
            state.prepare_and_map(config, KeyboardEvent::virtual_key(overflow_id, true)),
            None
        );
        assert_eq!(
            state.prepare_and_map(config, KeyboardEvent::virtual_key(overflow_id, false)),
            None
        );

        // Releasing slot 1 frees capacity for the new extra source.
        let release_1 = KeyboardEvent::virtual_key(1, false);
        assert_eq!(state.prepare_and_map(config, release_1), Some(release_1));
        state.complete_release(config, release_1);

        let accepted = KeyboardEvent::virtual_key(overflow_id, true);
        assert_eq!(state.prepare_and_map(config, accepted), Some(accepted));

        let releases: std::vec::Vec<_> = core::mem::take(&mut state).into_releases(config).collect();
        assert_eq!(
            releases,
            std::vec![
                KeyboardEvent::virtual_key(0, false),
                KeyboardEvent::virtual_key(overflow_id, false),
                KeyboardEvent::virtual_key(2, false),
                KeyboardEvent::virtual_key(3, false),
            ]
        );
    }

    #[test]
    fn cancelled_release_publish_preserves_tracking_for_disconnect_cleanup() {
        use std::collections::VecDeque;

        use embassy_futures::select::select;
        use embassy_time::Timer;

        use super::{
            PeripheralManager, SplitDriverError, SplitReader, SplitWriter, prepare_peripheral_key,
            release_peripheral_keys, take_peripheral_key_state,
        };
        use crate::event::{AsyncEventPublisher, AsyncPublishableEvent, KeyboardEvent, publish_event};
        use crate::split::{PeripheralMatrixConfig, SplitMessage};
        use crate::test_support::test_block_on;

        struct BlockingReleaseDriver {
            inbound: VecDeque<SplitMessage>,
        }

        impl SplitReader for BlockingReleaseDriver {
            async fn read(&mut self) -> Result<SplitMessage, SplitDriverError> {
                match self.inbound.pop_front() {
                    Some(msg) => Ok(msg),
                    None => core::future::pending().await,
                }
            }
        }

        impl SplitWriter for BlockingReleaseDriver {
            async fn write(&mut self, _message: &SplitMessage) -> Result<usize, SplitDriverError> {
                Ok(0)
            }
        }

        test_block_on(async {
            let _ = take_peripheral_key_state(0);
            KeyboardEvent::publisher_async().unwrap().clear();
            let mut sub = KeyboardEvent::subscriber();

            let cornix_right = PeripheralMatrixConfig {
                rows: 4,
                cols: 7,
                row_offset: 0,
                col_offset: 7,
            };

            // Pre-record right-half (3, 5) -> global (3, 12) as pressed, then saturate the
            // keyboard event channel so publishing its release blocks on backpressure.
            assert_eq!(
                prepare_peripheral_key(0, cornix_right, KeyboardEvent::key(3, 5, true)),
                Some(KeyboardEvent::key(3, 12, true))
            );
            for _ in 0..crate::KEYBOARD_EVENT_CHANNEL_SIZE {
                publish_event(KeyboardEvent::key(0, 0, true));
            }

            let driver = BlockingReleaseDriver {
                inbound: VecDeque::from([SplitMessage::Key(KeyboardEvent::key(3, 5, false))]),
            };
            let manager = PeripheralManager::new(
                driver,
                0,
                cornix_right,
                #[cfg(feature = "dfu_split")]
                crate::split::dfu::UpdatePolicy::MatchHash,
            );

            // Cancel the manager while `publish_event_async` is parked waiting for channel space.
            select(manager.run(), Timer::after_millis(5)).await;

            // Drain the saturated channel: the cancelled release never entered it.
            while let Some(ev) = sub.try_next_message_pure() {
                assert_ne!(ev, KeyboardEvent::key(3, 12, false));
            }

            // Disconnect cleanup must still see the unreleased key and publish its release.
            release_peripheral_keys(0, cornix_right).await;
            assert_eq!(sub.try_next_message_pure(), Some(KeyboardEvent::key(3, 12, false)));
            assert_eq!(sub.try_next_message_pure(), None);
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn peripheral_disconnect_releases_held_keys_modifiers_and_layers() {
        use std::collections::VecDeque;

        use embassy_futures::select::select;
        use embassy_time::Timer;
        use rmk_types::action::{Action, KeyAction};
        use rmk_types::connection::UsbState;
        use rmk_types::keycode::HidKeyCode;
        use rmk_types::modifier::ModifierCombination;

        use super::{
            PeripheralManager, SplitDriverError, SplitReader, SplitWriter, release_peripheral_keys,
            take_peripheral_key_state,
        };
        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::core_traits::Runnable;
        use crate::event::{AsyncEventPublisher, AsyncPublishableEvent, KeyboardEvent, publish_event_async};
        use crate::hid::Report;
        use crate::keyboard::Keyboard;
        use crate::keymap::{KeyMap, KeymapData};
        use crate::split::{PeripheralMatrixConfig, SplitMessage};
        use crate::state::set_usb_state;
        use crate::test_support::{drain_flash_channel, reset_connection_status, test_block_on};
        use crate::{k, mo};

        struct ScriptedSplitDriver {
            inbound: VecDeque<Result<SplitMessage, SplitDriverError>>,
        }

        impl SplitReader for ScriptedSplitDriver {
            async fn read(&mut self) -> Result<SplitMessage, SplitDriverError> {
                Timer::after_millis(1).await;
                self.inbound.pop_front().unwrap_or(Err(SplitDriverError::Disconnected))
            }
        }

        impl SplitWriter for ScriptedSplitDriver {
            async fn write(&mut self, _message: &SplitMessage) -> Result<usize, SplitDriverError> {
                Ok(0)
            }
        }

        test_block_on(async {
            let _ = take_peripheral_key_state(0);
            KeyboardEvent::publisher_async().unwrap().clear();
            reset_connection_status();
            set_usb_state(UsbState::Configured);
            USB_REPORT_CHANNEL.clear();

            let cornix_right = PeripheralMatrixConfig {
                rows: 4,
                cols: 7,
                row_offset: 0,
                col_offset: 7,
            };

            let mut layers = [[[KeyAction::No; 14]; 4]; 2];
            // Left half: A on layer 0, B on layer 1.
            layers[0][1][1] = k!(A);
            layers[1][1][1] = k!(B);
            // Right half (cols 7..=13): RShift at (3,11), MO(1) at (3,12), J/Kp1 at (1,10).
            layers[0][3][11] = KeyAction::Single(Action::Modifier(ModifierCombination::RSHIFT));
            layers[0][3][12] = mo!(1);
            layers[0][1][10] = k!(J);
            layers[1][1][10] = k!(Kp1);

            let mut behavior = BehaviorConfig::default();
            let positional: PositionalConfig<4, 14> = PositionalConfig::default();
            let mut data: KeymapData<4, 14, 2, 0> = KeymapData::new(layers);
            let keymap = KeyMap::new(&mut data, &mut behavior, &positional).await;
            let mut keyboard = Keyboard::new(&keymap);

            let driver = ScriptedSplitDriver {
                inbound: VecDeque::from([
                    // Hold MO(1), RShift, and (1,3)->(1,10) (resolves to Kp1 on layer 1), then drop link.
                    Ok(SplitMessage::Key(KeyboardEvent::key(3, 5, true))),
                    Ok(SplitMessage::Key(KeyboardEvent::key(3, 4, true))),
                    Ok(SplitMessage::Key(KeyboardEvent::key(1, 3, true))),
                    Err(SplitDriverError::Disconnected),
                ]),
            };
            let manager = PeripheralManager::new(
                driver,
                0,
                cornix_right,
                #[cfg(feature = "dfu_split")]
                crate::split::dfu::UpdatePolicy::MatchHash,
            );

            select(select(keyboard.run(), drain_flash_channel()), async {
                manager.run().await;
                release_peripheral_keys(0, cornix_right).await;
                Timer::after_millis(5).await;

                // Drain reports from the pre-disconnect chord and its synthetic disconnect release,
                // verifying the final report before new input is completely released (no mods, no keys).
                let mut last_report = None;
                while let Ok(report) = USB_REPORT_CHANNEL.try_receive() {
                    last_report = Some(report);
                }
                assert!(
                    matches!(
                        last_report,
                        Some(Report::KeyboardReport(r)) if r.modifier == 0 && r.keycodes == [0; 6]
                    ),
                    "disconnect must release held right-half key and RShift modifier, got {last_report:?}"
                );

                // Tap left-half (1,1): must emit unshifted Layer-0 'A' (proving MO(1) and RShift released).
                publish_event_async(KeyboardEvent::key(1, 1, true)).await;
                Timer::after_millis(2).await;
                publish_event_async(KeyboardEvent::key(1, 1, false)).await;
                Timer::after_millis(2).await;

                assert!(matches!(
                    USB_REPORT_CHANNEL.try_receive(),
                    Ok(Report::KeyboardReport(r))
                        if r.modifier == 0 && r.keycodes == [HidKeyCode::A as u8, 0, 0, 0, 0, 0]
                ));
                assert!(matches!(
                    USB_REPORT_CHANNEL.try_receive(),
                    Ok(Report::KeyboardReport(r)) if r.modifier == 0 && r.keycodes == [0; 6]
                ));
                assert!(USB_REPORT_CHANNEL.try_receive().is_err());
            })
            .await;
        });
    }
}

/// PeripheralManager runs on the central and manages communication with one split peripheral.
/// It publishes input events from that peripheral and sends the central's state changes back.
pub(crate) struct PeripheralManager<T: SplitReader + SplitWriter> {
    /// Receiver
    pub(crate) transceiver: T,
    /// Peripheral id
    pub(crate) id: usize,
    /// This peripheral's matrix size and placement in the central's keymap
    matrix_config: PeripheralMatrixConfig,
    #[cfg(feature = "dfu_split")]
    pub(crate) passthrough_crc: crate::crc32::Crc32,
    /// Whether to skip hash comparison and always flash firmware.
    #[cfg(feature = "dfu_split")]
    pub(crate) policy: crate::split::dfu::UpdatePolicy,
    /// Set after a chunk fails all retries — aborts subsequent writes.
    #[cfg(feature = "dfu_split")]
    pub(crate) dfu_aborted: bool,
}

impl<T: SplitReader + SplitWriter> PeripheralManager<T> {
    pub(crate) fn new(
        transceiver: T,
        id: usize,
        matrix_config: PeripheralMatrixConfig,
        #[cfg(feature = "dfu_split")] policy: crate::split::dfu::UpdatePolicy,
    ) -> Self {
        Self {
            transceiver,
            matrix_config,
            id,
            #[cfg(feature = "dfu_split")]
            passthrough_crc: crate::crc32::Crc32::new(),
            #[cfg(feature = "dfu_split")]
            policy,
            #[cfg(feature = "dfu_split")]
            dfu_aborted: false,
        }
    }

    /// Send a message to the peripheral, returning Err on disconnect.
    pub(crate) async fn send(&mut self, msg: &SplitMessage) -> Result<(), ()> {
        debug!("Sending message to peripheral {}: {:?}", self.id, msg);
        match self.transceiver.write(msg).await {
            Ok(_) => Ok(()),
            Err(SplitDriverError::Disconnected) => Err(()),
            Err(e) => {
                error!("SplitDriver write error: {:?}", e);
                Err(())
            }
        }
    }

    /// Run the manager.
    ///
    /// The manager receives from the peripheral and publishes input events.
    /// It also syncs the central's `ConnectionStatus` to the peripheral on every
    /// change as an informational signal
    pub(crate) async fn run(mut self) {
        use crate::event::EventSubscriber;

        let mut indicator_sub = crate::event::LedIndicatorEvent::subscriber();
        let mut layer_sub = crate::event::LayerChangeEvent::subscriber();
        // Subscribe before the initial send so any change racing past the
        // snapshot is still delivered to us.
        let mut connection_sub = crate::event::ConnectionStatusChangeEvent::subscriber();
        #[cfg(feature = "_ble")]
        let mut clear_peer_sub = crate::event::ClearPeerEvent::subscriber();
        #[cfg(feature = "display")]
        let mut wpm_sub = crate::event::WpmUpdateEvent::subscriber();
        #[cfg(feature = "display")]
        let mut modifier_sub = crate::event::ModifierEvent::subscriber();
        let mut sleep_sub = crate::event::SleepStateEvent::subscriber();
        #[cfg(feature = "dfu_split")]
        let mut dfu_sub = DfuCmdEvent::subscriber();

        // Send the current state when the session starts.
        for message in [
            SplitMessage::ConnectionStatus(crate::state::current_connection_status()),
            SplitMessage::KeyboardIndicator(crate::keyboard::current_led_indicator().into_bits()),
            SplitMessage::SleepState(crate::state::current_sleep_state()),
        ] {
            if self.send(&message).await.is_err() {
                return;
            }
        }

        #[cfg(feature = "dfu_split")]
        self.check_firmware_update().await;

        loop {
            // Use select_biased_with_feature to handle feature-gated subscriber arms
            let next_event_to_peri = async {
                crate::select_biased_with_feature! {
                    e = indicator_sub.next_event().fuse() => SplitMessage::KeyboardIndicator(e.0.into_bits()),
                    e = layer_sub.next_event().fuse() => SplitMessage::Layer(e.0),
                    e = connection_sub.next_event().fuse() => SplitMessage::ConnectionStatus(e.0),
                    with_feature("_ble"): _ = clear_peer_sub.next_event().fuse() => {
                        #[cfg(feature = "storage")]
                        {
                            use {crate::split::ble::PeerAddress, crate::storage::{StorageItem, store_unchecked}};
                            store_unchecked(StorageItem::PeerAddress(PeerAddress::new(self.id as u8, false, [0; 6]))).await;
                        }
                        crate::split::ble::central::mark_peers_cleared();
                        SplitMessage::ClearPeer
                    },
                    e = sleep_sub.next_event().fuse() => SplitMessage::SleepState(e.0),
                    with_feature("display"): e = wpm_sub.next_event().fuse() => SplitMessage::Wpm(e.0),
                    with_feature("display"): e = modifier_sub.next_event().fuse() => SplitMessage::Modifier(e.modifier.into_bits()),
                }
            };

            #[cfg(feature = "dfu_split")]
            let event_or_signal = select(next_event_to_peri, dfu_sub.next_message_pure()).fuse();
            #[cfg(not(feature = "dfu_split"))]
            let event_or_signal = next_event_to_peri;

            match select(self.transceiver.read(), event_or_signal).await {
                Either::First(read_result) => match read_result {
                    #[cfg(feature = "dfu_split")]
                    Ok(SplitMessage::FirmwareHashResponse(hash)) => {
                        self.handle_proactive_hash(hash).await;
                    }
                    Ok(split_message) => self.process_peripheral_message(split_message).await,
                    Err(SplitDriverError::Disconnected) => return,
                    Err(e) => error!("Peripheral message read error: {:?}", e),
                },
                #[cfg(feature = "dfu_split")]
                Either::Second(Either::First(msg)) => {
                    let clear_peer = matches!(msg, SplitMessage::ClearPeer);
                    if self.send(&msg).await.is_err() || clear_peer {
                        return;
                    }
                }
                #[cfg(feature = "dfu_split")]
                Either::Second(Either::Second(cmd_event)) => {
                    self.handle_dfu_event(cmd_event).await;
                }
                #[cfg(not(feature = "dfu_split"))]
                Either::Second(msg) => {
                    let clear_peer = matches!(msg, SplitMessage::ClearPeer);
                    if self.send(&msg).await.is_err() || clear_peer {
                        return;
                    }
                }
            }
        }
    }

    /// Process a single message from the peripheral.
    async fn process_peripheral_message(&self, split_message: SplitMessage) {
        trace!("Got message from peripheral: {:?}", split_message);
        match split_message {
            SplitMessage::Key(e) => {
                if let KeyboardEventSource::Key(key_pos) = e.source
                    && (key_pos.row >= self.matrix_config.rows || key_pos.col >= self.matrix_config.cols)
                {
                    error!("Invalid peripheral row/col: {} {}", key_pos.row, key_pos.col);
                    return;
                }
                if let Some(mapped) = prepare_peripheral_key(self.id, self.matrix_config, e) {
                    publish_event_async(mapped).await;
                    if !e.pressed {
                        complete_peripheral_key_release(self.id, self.matrix_config, e);
                    }
                } else if e.pressed {
                    warn!("Dropped untracked peripheral key press: {:?}", e);
                }
            }
            // Non-key events are drop-on-full to keep the split read loop responsive.
            SplitMessage::Pointing(e) => publish_event(e),
            SplitMessage::BatteryStatus(state) => set_peripheral_battery(self.id, state.0),
            #[cfg(feature = "dfu_split")]
            SplitMessage::FirmwareHashResponse(hash) => {
                info!("dfu_split: stale hash response ({:#x}) in event loop", hash);
            }
            #[cfg(feature = "dfu_split")]
            SplitMessage::FirmwareChunkAck { offset, crc: _ } => {
                info!("dfu_split: stale chunk ack (offset {}) in event loop, ignoring", offset);
            }
            #[cfg(feature = "dfu_split")]
            SplitMessage::FirmwareUpdateConfirm => {
                info!("dfu_split: stale update confirm in event loop, ignoring");
            }
            _ => warn!("{:?} should not come from peripheral", split_message),
        }
    }
}
