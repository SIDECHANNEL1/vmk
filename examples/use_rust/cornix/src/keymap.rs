use rmk::types::action::{Action, EncoderAction, KeyAction};
use rmk::types::constants::NUM_BLE_PROFILES;
use rmk::{a, encoder, k, shifted, user};

pub(crate) const ROW: usize = 4;
pub(crate) const COL: usize = 14;
pub(crate) const NUM_LAYER: usize = 5;
pub(crate) const NUM_ENCODER: usize = 2;

const LOWER: KeyAction = KeyAction::Single(Action::TriLayerLower);
const UPPER: KeyAction = KeyAction::Single(Action::TriLayerUpper);
const BT_CLR: KeyAction = KeyAction::Single(Action::User(NUM_BLE_PROFILES as u8 + 2));

/// Default Cornix LP keymap: a 1:1 port of the Toucan 2 42-key layout
/// (`examples/use_rust/toucan2/src/keymap.rs`: BASE/NAV/SYM/ADJ/MOU, RMK tri-layer
/// `NAV + SYM -> ADJ`, 5 BLE profiles) onto Cornix's 4x14 matrix.
///
/// Cornix's 48 keys form the same 4x6 grid per half as Toucan 2, so every Toucan 2
/// position maps directly:
/// - left half:  Toucan 2 col c (0..6) -> Cornix global col c
/// - right half: Toucan 2 col 6+k      -> Cornix global col 12-k (the right matrix is
///   mirrored: global col 12 is the innermost right key, col 7 the outermost)
/// - the six extra bottom-row keys (left c0..c2, right c7..c9) carry the modifiers
///   Toucan 2 leaves unbound on its dead corners
/// - the two EC11 push switches sit at `(2,6)` (CapsLock) and `(1,13)` (AudioMute)
/// - layer 4 (MOU) stays fully transparent: Cornix has no trackpad to activate it
#[rustfmt::skip]
pub const fn get_default_keymap() -> [[[KeyAction; COL]; ROW]; NUM_LAYER] {
    [
        // Layer 0: BASE
        [
            [k!(Tab),    k!(Q), k!(W), k!(E), k!(R),  k!(T),     a!(No), k!(Backspace),   k!(P),   k!(O),   k!(I),     k!(U),   k!(Y),   a!(No)],
            [k!(LCtrl),  k!(A), k!(S), k!(D), k!(F),  k!(G),     a!(No), k!(Quote),       k!(Semicolon), k!(L), k!(K), k!(J), k!(H), k!(AudioMute)],
            [k!(LShift), k!(Z), k!(X), k!(C), k!(V),  k!(B),     k!(CapsLock), k!(Escape),      k!(Slash), k!(Dot), k!(Comma), k!(M), k!(N), a!(No)],
            [k!(LCtrl),  k!(LAlt), k!(LGui), k!(LGui), LOWER, k!(Space), a!(No), k!(RCtrl),      k!(RAlt), k!(RGui), k!(RAlt), UPPER, k!(Enter), a!(No)],
        ],
        // Layer 1: NAV (numbers, 5 BLE profiles + BT_CLR, arrows)
        [
            [k!(Tab),    k!(Kc1),  k!(Kc2),  k!(Kc3),  k!(Kc4),  k!(Kc5),  a!(No), k!(Backspace), k!(Kc0), k!(Kc9), k!(Kc8), k!(Kc7), k!(Kc6), a!(No)],
            [BT_CLR,     user!(0), user!(1), user!(2), user!(3), user!(4), a!(No), a!(Transparent), a!(Transparent), k!(Right), k!(Up), k!(Down), k!(Left), a!(Transparent)],
            [k!(LShift), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), a!(Transparent), k!(Space), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt), a!(Transparent), k!(Enter), a!(No)],
        ],
        // Layer 2: SYM (shifted numbers and symbols)
        [
            [k!(Tab),    shifted!(Kc1), shifted!(Kc2), shifted!(Kc3), shifted!(Kc4), shifted!(Kc5), a!(No), k!(Backspace), shifted!(Kc0), shifted!(Kc9), k!(KpAsterisk), shifted!(Kc7), shifted!(Kc6), a!(No)],
            [k!(LCtrl),  a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No), k!(Grave), k!(Backslash), k!(RightBracket), k!(LeftBracket), k!(Equal), k!(Minus), a!(Transparent)],
            [k!(LShift), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), shifted!(Grave), shifted!(Backslash), shifted!(RightBracket), shifted!(LeftBracket), shifted!(Equal), shifted!(Minus), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), a!(Transparent), k!(Space), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt), a!(Transparent), k!(Enter), a!(No)],
        ],
        // Layer 3: ADJ (F-keys, media; reached by holding LOWER + UPPER)
        [
            [a!(Transparent), a!(Transparent), k!(F7), k!(F8), k!(F9), k!(F12), a!(No), k!(Backspace), a!(Transparent), a!(Transparent), k!(AudioVolUp), k!(AudioMute), k!(AudioVolDown), a!(No)],
            [k!(LCtrl),       a!(Transparent), k!(F4), k!(F5), k!(F6), k!(F11), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [k!(LShift),      a!(Transparent), k!(F1), k!(F2), k!(F3), k!(F10), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), LOWER, k!(Space), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt), UPPER, k!(Enter), a!(No)],
        ],
        // Layer 4: MOU (Toucan 2 activates this from its TPS43 touchpad; Cornix has none)
        [
            [a!(Transparent); COL],
            [a!(Transparent); COL],
            [a!(Transparent); COL],
            [a!(Transparent); COL],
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
