use rmk::types::action::{Action, EncoderAction, KeyAction};
use rmk::types::constants::NUM_BLE_PROFILES;
use rmk::{a, encoder, k, mo, shifted, user};

pub(crate) const ROW: usize = 4;
pub(crate) const COL: usize = 14;
pub(crate) const NUM_LAYER: usize = 3;
pub(crate) const NUM_ENCODER: usize = 2;

const BT_CLR: KeyAction = KeyAction::Single(Action::User(NUM_BLE_PROFILES as u8 + 2));

/// Default Cornix LP 50-position keymap across 3 layers (0: default, 1: lower, 2: raise).
///
/// Grid cells are indexed `[row][global_col]` (`0..4`, `0..14`). Right-half physical left-to-right
/// columns map to global columns `12..=7`, and the two EC11 push switches sit at `(2,6)` (left)
/// and `(1,13)` (right), matching `cornix-layouts.dtsi` and `cornix.keymap`.
#[rustfmt::skip]
pub const fn get_default_keymap() -> [[[KeyAction; COL]; ROW]; NUM_LAYER] {
    [
        // Layer 0: default
        [
            [k!(Tab),        k!(Q),           k!(W),           k!(E),    k!(R),   k!(T),     a!(No),        k!(Backspace),   k!(P),           k!(O),           k!(I),      k!(U),     k!(Y),     a!(No)],
            [k!(LCtrl),      k!(A),           k!(S),           k!(D),    k!(F),   k!(G),     a!(No),        k!(Quote),       k!(Semicolon),   k!(L),           k!(K),      k!(J),     k!(H),     k!(AudioMute)],
            [k!(LShift),     k!(Z),           k!(X),           k!(C),    k!(V),   k!(B),     k!(CapsLock),  k!(Escape),      k!(Slash),       k!(Dot),         k!(Comma),  k!(M),     k!(N),     a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), mo!(1),  k!(Space), a!(No),        a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt),   mo!(2),    k!(Enter), a!(No)],
        ],
        // Layer 1: lower (numbers, 5 BLE profiles + BT_CLR, arrows)
        [
            [k!(Tab),        k!(Kc1),         k!(Kc2),         k!(Kc3),         k!(Kc4),         k!(Kc5),   a!(No),          k!(Backspace),   k!(Kc0),         k!(Kc9),         k!(Kc8),         k!(Kc7),         k!(Kc6),         a!(No)],
            [BT_CLR,         user!(0),        user!(1),        user!(2),        user!(3),        user!(4),  a!(No),          a!(Transparent), a!(Transparent), k!(Right),       k!(Up),          k!(Down),        k!(Left),        a!(Transparent)],
            [k!(LShift),     a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No),    a!(No),          a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), k!(Space), a!(No),          a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt),        a!(Transparent), k!(Enter),       a!(No)],
        ],
        // Layer 2: raise (shifted numbers and symbols)
        [
            [k!(Tab),        shifted!(Kc1),   shifted!(Kc2),   shifted!(Kc3),   shifted!(Kc4),   shifted!(Kc5), a!(No),      k!(Backspace),   shifted!(Kc0),       shifted!(Kc9),          shifted!(Kc8),         shifted!(Kc7),   shifted!(Kc6),   a!(No)],
            [k!(LCtrl),      a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No),    k!(Grave),       k!(Backslash),       k!(RightBracket),       k!(LeftBracket),       k!(Equal),       k!(Minus),       a!(No)],
            [k!(LShift),     a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No),    shifted!(Grave), shifted!(Backslash), shifted!(RightBracket), shifted!(LeftBracket), shifted!(Equal), shifted!(Minus), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), k!(Space),     a!(No),      a!(Transparent), a!(Transparent),     a!(Transparent),        k!(RAlt),              a!(Transparent), k!(Enter),       a!(No)],
        ],
    ]
}

/// Default Cornix LP rotary encoder bindings (encoder 0 = left volume, encoder 1 = right page scroll).
pub const fn get_default_encoder_map() -> [[EncoderAction; NUM_ENCODER]; NUM_LAYER] {
    [
        [
            encoder!(k!(AudioVolUp), k!(AudioVolDown)),
            encoder!(k!(PageUp), k!(PageDown)),
        ],
        [
            encoder!(k!(AudioVolUp), k!(AudioVolDown)),
            encoder!(k!(PageUp), k!(PageDown)),
        ],
        [
            encoder!(k!(AudioVolUp), k!(AudioVolDown)),
            encoder!(k!(PageUp), k!(PageDown)),
        ],
    ]
}
