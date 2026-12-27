use rmk::types::action::{Action, EncoderAction, KeyAction};
use rmk::types::constants::NUM_BLE_PROFILES;
use rmk::types::modifier::ModifierCombination;
use rmk::{a, encoder, k, kbctrl, ltp, mo, mtp, shifted, to, user, wm};

pub(crate) const ROW: usize = 4;
pub(crate) const COL: usize = 14;
pub(crate) const NUM_LAYER: usize = 5;
pub(crate) const NUM_ENCODER: usize = 2;

/// Morse profile index for thumb layer-tap keys (`PermissiveHold`, 200 ms, quick-tap 200 ms).
pub(crate) const LT_PROFILE: u8 = 0;
/// Morse profile index for mod-tap keys (`HoldOnOtherPress`, 200 ms, quick-tap 200 ms).
pub(crate) const MT_PROFILE: u8 = 1;

const BT_NEXT: KeyAction = KeyAction::Single(Action::User(NUM_BLE_PROFILES as u8));
const BT_PREV: KeyAction = KeyAction::Single(Action::User(NUM_BLE_PROFILES as u8 + 1));

/// Default Cornix LP keymap: the owner's live Toucan 2 keymap transcribed from
/// `studio-live-now.json` (42 bindings x 5 layers: BASE / Num / V / ADJ / BLE).
///
/// Toucan 2 4x12 grid -> Cornix 4x14 grid:
/// - left half:  Toucan 2 col c (0..6) -> Cornix global col c
/// - right half: Toucan 2 col c (6..12) -> Cornix global col 18-c
///   (6 -> 12, 7 -> 11, 8 -> 10, 9 -> 9, 10 -> 8, 11 -> 7)
/// - thumbs (positions 36..41, Toucan cols 3,4,5 and 6,7,8) -> Cornix row 3
///   cols 3,4,5 and 12,11,10
/// - Cornix-only cells: row 3 c0..c2 = LCtrl/LAlt/LGui, c7..c9 = RCtrl/RAlt/RGui,
///   row 2 c6 (left encoder push) = CapsLock, row 1 c13 (right encoder push) =
///   AudioMute on layer 0 only; on layers 1-4 those cells are Transparent.
///   Unpopulated matrix corners stay No.
///
/// The owner's Toucan 2 runs with the persisted Ctrl/GUI swap ON, so modifier
/// codes are transcribed swap-applied (raw 0xE3 -> LCtrl, 0xE0 -> LGui,
/// 0xE4 -> RGui, 0xE7 -> RCtrl; Shift/Alt unchanged) so the host sees the same
/// modifiers on Cornix, whose swap defaults off.
///
/// Source quirks preserved as no-ops:
/// - layer 3 r0 c0: `&mo TAB` (invalid momentary-layer parameter) -> No
/// - layer 3 r2 c0: `&bt LSHFT` (invalid Bluetooth command parameter) -> No
/// - layer 1 r2 c1: `&studio_unlock` has no RMK key action (Rynk unlock is the
///   hardware `unlock_keys` chord in `central.rs`) -> No
/// - layer 4 `&bt BT_DISC n` has no one-shot RMK action; mapped to `user!(n)`
///   (selects profile n; holding it 5 s disconnects that profile)
#[rustfmt::skip]
pub const fn get_default_keymap() -> [[[KeyAction; COL]; ROW]; NUM_LAYER] {
    [
        // Layer 0: BASE
        [
            [k!(Tab),    k!(Q), k!(W), k!(E), k!(R), k!(T),     a!(No), k!(Minus),      k!(P),     k!(O),     k!(I),     k!(U),     k!(Y),     a!(No)],
            [k!(LShift), k!(A), k!(S), k!(D), k!(F), k!(G),     a!(No), k!(RShift),     k!(Semicolon), k!(L), k!(K),     k!(J),     k!(H),     k!(AudioMute)],
            [mtp!(Tab, ModifierCombination::LCTRL, MT_PROFILE), k!(Z), k!(X), k!(C), k!(V), k!(B), k!(CapsLock), k!(RCtrl), k!(Slash), k!(Dot), k!(Comma), k!(M), k!(N), a!(No)],
            [k!(LCtrl), k!(LAlt), k!(LGui), mtp!(Language2, ModifierCombination::LALT, MT_PROFILE), mtp!(Escape, ModifierCombination::LGUI, MT_PROFILE), ltp!(1, Space, LT_PROFILE), a!(No), k!(RCtrl), k!(RAlt), k!(RGui), mtp!(Language1, ModifierCombination::RALT, MT_PROFILE), mtp!(Backspace, ModifierCombination::RGUI, MT_PROFILE), ltp!(2, Enter, LT_PROFILE), a!(No)],
        ],
        // Layer 1: Num
        [
            [k!(Tab),  k!(Kc1), k!(Kc2), k!(Kc3), k!(Kc4), k!(Kc5), a!(No), k!(Backspace), shifted!(Kc5), wm!(Kc8, ModifierCombination::LGUI), shifted!(Equal), k!(Equal), k!(Kc6), a!(No)],
            [to!(4),   k!(Kc1), k!(Kc2), k!(Kc3), k!(Kc4), k!(Kc5), a!(No), a!(Transparent), k!(Kc0), k!(Kc9), k!(Kc8), k!(Kc7), k!(Kc6), a!(Transparent)],
            [k!(CapsLock), a!(No) /* &studio_unlock */, a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), k!(Slash), k!(Dot), k!(Comma), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), a!(Transparent), k!(Space), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), k!(RAlt), a!(Transparent), k!(Enter), a!(No)],
        ],
        // Layer 2: V (symbols)
        [
            [k!(Tab),    shifted!(Kc1), shifted!(Kc2), shifted!(Kc3), shifted!(Kc4), shifted!(Kc5), a!(No), kbctrl!(Bootloader), shifted!(Kc0), shifted!(Kc9), k!(KpAsterisk), shifted!(Kc7), shifted!(Kc6), a!(No)],
            [shifted!(Kc9), shifted!(Kc1), shifted!(Kc4), shifted!(Quote), k!(Quote), shifted!(Grave), a!(No), shifted!(Kc0), k!(Backslash), k!(Right), k!(Up), k!(Down), k!(Left), a!(Transparent)],
            [k!(LShift), a!(Transparent), a!(Transparent), a!(Transparent), shifted!(LeftBracket), k!(LeftBracket), a!(Transparent), a!(No), k!(Grave), k!(PageUp), k!(PageDown), shifted!(RightBracket), k!(RightBracket), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(LGui), a!(Transparent), a!(Transparent), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(No), a!(Transparent), a!(Transparent), a!(No)],
        ],
        // Layer 3: ADJ
        [
            [a!(No) /* &mo TAB typo */, a!(Transparent), k!(F7), k!(F8), k!(F9), k!(F12), a!(No), k!(Backspace), a!(Transparent), a!(Transparent), k!(AudioVolUp), k!(AudioMute), k!(AudioVolDown), a!(No)],
            [k!(LCtrl), a!(Transparent), k!(F4), k!(F5), k!(F6), k!(F11), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [a!(No) /* &bt LSHFT typo */, k!(F1), k!(F2), k!(F3), k!(F10), a!(Transparent), a!(Transparent), k!(LGui), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), mo!(1), k!(Space), k!(Enter), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(No), k!(RAlt), mo!(2), a!(No)],
        ],
        // Layer 4: BLE
        [
            [kbctrl!(Bootloader), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), BT_NEXT, a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), user!(1), user!(0), BT_PREV, a!(No), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [k!(CapsLock), a!(Transparent), a!(Transparent), user!(3), user!(1) /* BT_DISC 1 */, user!(0) /* BT_DISC 0 */, a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(No)],
            [a!(Transparent), a!(Transparent), a!(Transparent), k!(MouseBtn3), k!(MouseBtn1), to!(0), a!(No), a!(Transparent), a!(Transparent), a!(Transparent), k!(MouseBtn3), k!(MouseBtn2), k!(MouseBtn1), a!(No)],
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
