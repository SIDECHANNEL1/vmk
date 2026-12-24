//! Wire format of the stock RMK split protocol.
//!
//! Stock BLE split peripherals (RMK builds before the current `SplitMessage`
//! layout) speak the variant order below. Only the messages that cross a
//! central <-> peripheral link are converted; everything else stays on the
//! current protocol.

use rmk_types::battery::{BatteryStatus, ChargeState};
use serde::{Deserialize, Serialize};

use crate::event::{
    AxisEvent, BatteryStatusEvent, KeyPos, KeyboardEvent, KeyboardEventSource, PointingEvent, RotaryEncoderPos,
};
use crate::split::SplitMessage;
use crate::split::driver::SplitDriverError;

/// The stock `SplitMessage` enum. Variant order is its postcard wire format.
#[derive(Serialize, Deserialize)]
#[repr(u8)]
enum LegacySplitMessage {
    Key(LegacyKeyboardEvent),
    Pointing(LegacyPointingEvent),
    LedState(bool),
    ConnectionState(bool),
    Address([u8; 6]),
    ClearPeer,
    KeyboardIndicator(u8),
    Layer(u8),
    BatteryState(LegacyBatteryStateEvent),
}

/// Stock `KeyboardEvent`: `{ pressed, pos }` where `pos` has only key and
/// rotary encoder positions.
#[derive(Serialize, Deserialize)]
struct LegacyKeyboardEvent {
    pressed: bool,
    pos: LegacyKeyboardEventPos,
}

#[derive(Serialize, Deserialize)]
enum LegacyKeyboardEventPos {
    Key(KeyPos),
    RotaryEncoder(RotaryEncoderPos),
}

/// Stock `PointingEvent` was a tuple struct over the three axes.
#[derive(Serialize, Deserialize)]
struct LegacyPointingEvent([AxisEvent; 3]);

/// Stock `BatteryStateEvent`.
#[derive(Serialize, Deserialize)]
enum LegacyBatteryStateEvent {
    NotAvailable,
    Normal(u8),
    Charging,
    Charged,
}

impl From<LegacyKeyboardEvent> for KeyboardEvent {
    fn from(event: LegacyKeyboardEvent) -> Self {
        let source = match event.pos {
            LegacyKeyboardEventPos::Key(key_pos) => KeyboardEventSource::Key(key_pos),
            LegacyKeyboardEventPos::RotaryEncoder(pos) => KeyboardEventSource::RotaryEncoder(pos),
        };
        Self {
            pressed: event.pressed,
            source,
        }
    }
}

impl TryFrom<KeyboardEvent> for LegacyKeyboardEvent {
    type Error = ();

    fn try_from(event: KeyboardEvent) -> Result<Self, Self::Error> {
        let pos = match event.source {
            KeyboardEventSource::Key(key_pos) => LegacyKeyboardEventPos::Key(key_pos),
            KeyboardEventSource::RotaryEncoder(pos) => LegacyKeyboardEventPos::RotaryEncoder(pos),
            _ => return Err(()),
        };
        Ok(Self {
            pressed: event.pressed,
            pos,
        })
    }
}

fn current_battery_status(state: LegacyBatteryStateEvent) -> BatteryStatus {
    match state {
        LegacyBatteryStateEvent::NotAvailable => BatteryStatus::Unavailable,
        LegacyBatteryStateEvent::Normal(level) => BatteryStatus::Available {
            charge_state: ChargeState::Discharging,
            level: Some(level),
        },
        LegacyBatteryStateEvent::Charging => BatteryStatus::Available {
            charge_state: ChargeState::Charging,
            level: None,
        },
        LegacyBatteryStateEvent::Charged => BatteryStatus::Available {
            charge_state: ChargeState::Charging,
            level: Some(100),
        },
    }
}

fn legacy_battery_state(status: BatteryStatus) -> LegacyBatteryStateEvent {
    match status {
        BatteryStatus::Unavailable => LegacyBatteryStateEvent::NotAvailable,
        BatteryStatus::Available { charge_state, level } => match charge_state {
            ChargeState::Charging => LegacyBatteryStateEvent::Charging,
            ChargeState::Discharging | ChargeState::Unknown => match level {
                Some(level) => LegacyBatteryStateEvent::Normal(level),
                None => LegacyBatteryStateEvent::NotAvailable,
            },
        },
    }
}

/// Decode a message from a stock peripheral into the current representation.
///
/// Only the peripheral -> central variants exist in this direction.
pub(crate) fn decode_legacy(data: &[u8]) -> Result<SplitMessage, SplitDriverError> {
    let message: LegacySplitMessage = postcard::from_bytes(data).map_err(|_| SplitDriverError::DeserializeError)?;
    match message {
        LegacySplitMessage::Key(event) => Ok(SplitMessage::Key(event.into())),
        LegacySplitMessage::Pointing(event) => Ok(SplitMessage::Pointing(PointingEvent {
            device_id: 0,
            axes: event.0,
        })),
        LegacySplitMessage::BatteryState(state) => Ok(SplitMessage::BatteryStatus(BatteryStatusEvent(
            current_battery_status(state),
        ))),
        _ => Err(SplitDriverError::DeserializeError),
    }
}

/// Encode a central -> peripheral message in the stock layout.
///
/// Returns `Ok(None)` when the current message has no stock equivalent; the
/// caller must not send it — variant 8, for example, is `SleepState` here but
/// `BatteryState` in the stock enum.
pub(crate) fn encode_legacy(message: &SplitMessage, buffer: &mut [u8]) -> Result<Option<usize>, SplitDriverError> {
    let legacy = match message {
        SplitMessage::Key(event) => match LegacyKeyboardEvent::try_from(*event) {
            Ok(event) => LegacySplitMessage::Key(event),
            Err(()) => return Ok(None),
        },
        SplitMessage::Pointing(event) => LegacySplitMessage::Pointing(LegacyPointingEvent(event.axes)),
        SplitMessage::LedState(state) => LegacySplitMessage::LedState(*state),
        // Stock peripherals gate their key events on ConnectionState, while the
        // current central publishes peripheral keys regardless of host
        // connection, so always report a connected state to keep keys flowing.
        SplitMessage::ConnectionStatus(_) => LegacySplitMessage::ConnectionState(true),
        SplitMessage::Address(address) => LegacySplitMessage::Address(*address),
        SplitMessage::ClearPeer => LegacySplitMessage::ClearPeer,
        SplitMessage::KeyboardIndicator(indicator) => LegacySplitMessage::KeyboardIndicator(*indicator),
        SplitMessage::Layer(layer) => LegacySplitMessage::Layer(*layer),
        SplitMessage::BatteryStatus(status) => LegacySplitMessage::BatteryState(legacy_battery_state(status.0)),
        _ => return Ok(None),
    };
    let bytes = postcard::to_slice(&legacy, buffer).map_err(|_| SplitDriverError::SerializeError)?;
    Ok(Some(bytes.len()))
}

#[cfg(test)]
mod tests {
    use rmk_types::battery::{BatteryStatus, ChargeState};
    use rmk_types::connection::{ConnectionStatus, UsbState};

    use super::{decode_legacy, encode_legacy};
    use crate::event::{BatteryStatusEvent, KeyPos, KeyboardEvent, KeyboardEventSource, RotaryEncoderPos};
    use crate::input_device::rotary_encoder::Direction;
    use crate::split::SplitMessage;

    fn encode(message: &SplitMessage) -> Option<std::vec::Vec<u8>> {
        let mut buffer = [0; crate::split::SPLIT_MESSAGE_MAX_SIZE];
        let len = encode_legacy(message, &mut buffer).unwrap()?;
        Some(buffer[..len].to_vec())
    }

    #[test]
    fn legacy_key_event_decodes_to_current_key_position() {
        // SplitMessage::Key (0), pressed = true, KeyboardEventPos::Key (0), row 2, col 5.
        let message = decode_legacy(&[0, 1, 0, 2, 5]).unwrap();
        let SplitMessage::Key(event) = message else {
            panic!("expected a key message");
        };
        assert_eq!(
            event,
            KeyboardEvent {
                pressed: true,
                source: KeyboardEventSource::Key(KeyPos { row: 2, col: 5 }),
            }
        );
    }

    #[test]
    fn legacy_rotary_encoder_event_decodes_to_current_position() {
        // SplitMessage::Key (0), pressed = true, KeyboardEventPos::RotaryEncoder (1), id 7, Clockwise (0).
        let message = decode_legacy(&[0, 1, 1, 7, 0]).unwrap();
        let SplitMessage::Key(event) = message else {
            panic!("expected a key message");
        };
        assert_eq!(
            event,
            KeyboardEvent {
                pressed: true,
                source: KeyboardEventSource::RotaryEncoder(RotaryEncoderPos {
                    id: 7,
                    direction: Direction::Clockwise,
                }),
            }
        );
    }

    #[test]
    fn legacy_led_state_encodes_with_stock_variant_index() {
        assert_eq!(encode(&SplitMessage::LedState(true)), Some(std::vec![2, 1]));
        assert_eq!(encode(&SplitMessage::LedState(false)), Some(std::vec![2, 0]));
    }

    #[test]
    fn legacy_connection_state_always_allows_peripheral_keys() {
        let inactive = ConnectionStatus::new();
        assert_eq!(encode(&SplitMessage::ConnectionStatus(inactive)), Some(std::vec![3, 1]));

        let usb = ConnectionStatus {
            usb: UsbState::Configured,
            ..ConnectionStatus::new()
        };
        assert_eq!(encode(&SplitMessage::ConnectionStatus(usb)), Some(std::vec![3, 1]));
    }

    #[test]
    fn newer_messages_are_not_sent_to_legacy_peripherals() {
        // SleepState is variant 8 in the current Cornix build, which the stock
        // enum reads as BatteryState; it must be skipped, not sent.
        assert_eq!(encode(&SplitMessage::SleepState(true)), None);
        assert_eq!(encode(&SplitMessage::SleepState(false)), None);
    }

    #[test]
    fn legacy_battery_state_decodes_to_current_battery_status() {
        let cases: [(&[u8], BatteryStatus); 4] = [
            (&[8, 0], BatteryStatus::Unavailable),
            (
                &[8, 1, 73],
                BatteryStatus::Available {
                    charge_state: ChargeState::Discharging,
                    level: Some(73),
                },
            ),
            (
                &[8, 2],
                BatteryStatus::Available {
                    charge_state: ChargeState::Charging,
                    level: None,
                },
            ),
            (
                &[8, 3],
                BatteryStatus::Available {
                    charge_state: ChargeState::Charging,
                    level: Some(100),
                },
            ),
        ];
        for (bytes, expected) in cases {
            let message = decode_legacy(bytes).unwrap();
            let SplitMessage::BatteryStatus(event) = message else {
                panic!("expected a battery message");
            };
            assert_eq!(event, BatteryStatusEvent(expected));
        }
    }
}
