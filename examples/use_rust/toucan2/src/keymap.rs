use rmk::types::action::{Action, KeyAction, TouchAction, TouchGesture};
use rmk::types::constants::NUM_BLE_PROFILES;
use rmk::types::modifier::ModifierCombination;
use rmk::{a, k, mo, shifted, user, wm};

pub(crate) const ROW: usize = 4;
pub(crate) const COL: usize = 12;
pub(crate) const NUM_LAYER: usize = 5;
pub(crate) const NUM_TOUCHPAD: usize = 1;

const LOWER: KeyAction = KeyAction::Single(Action::TriLayerLower);
const UPPER: KeyAction = KeyAction::Single(Action::TriLayerUpper);
const BT_CLR: KeyAction = KeyAction::Single(Action::User(NUM_BLE_PROFILES as u8 + 2));
const CTRL_GUI: ModifierCombination = ModifierCombination::new().with_left_ctrl(true).with_left_gui(true);

/// Default Toucan 2 42-key keymap (BASE=0, NAV=1, SYM=2, ADJ=3, MOU=4).
///
/// Faithfully matches `vmk-toucan2/config/toucan.keymap` with RMK tri-layer (`NAV + SYM -> ADJ`)
/// and 5 BLE profiles (`user!(0..=4)` + `BT_CLR`), without adding extra default bindings.
/// Additional RMK actions (such as `SwapCtrlGuiToggle`, `Bootloader`, or `OUT_TOG`) can be
/// assigned live through VMK Studio over Rynk.
#[rustfmt::skip]
pub const fn get_default_keymap() -> [[[KeyAction; COL]; ROW]; NUM_LAYER] {
    [
        // Layer 0: BASE
        [
            [k!(Tab),    k!(Q), k!(W), k!(E), k!(R),  k!(T),     k!(Y),   k!(U), k!(I),     k!(O),   k!(P),         k!(Backspace)],
            [k!(LCtrl),  k!(A), k!(S), k!(D), k!(F),  k!(G),     k!(H),   k!(J), k!(K),     k!(L),   k!(Semicolon), k!(Quote)],
            [k!(LShift), k!(Z), k!(X), k!(C), k!(V),  k!(B),     k!(N),   k!(M), k!(Comma), k!(Dot), k!(Slash),     k!(Escape)],
            [a!(No),     a!(No), a!(No), k!(LGui), LOWER, k!(Space), k!(Enter), UPPER, k!(RAlt), a!(No), a!(No), a!(No)],
        ],
        // Layer 1: NAV (numbers, 5 BLE profiles + BT_CLR, arrows; Rynk unlock uses hardware unlock_keys)
        [
            [k!(Tab),    k!(Kc1),  k!(Kc2),  k!(Kc3),  k!(Kc4),  k!(Kc5),  k!(Kc6),  k!(Kc7),  k!(Kc8), k!(Kc9),   k!(Kc0),        k!(Backspace)],
            [BT_CLR,     user!(0), user!(1), user!(2), user!(3), user!(4), k!(Left), k!(Down), k!(Up),  k!(Right), a!(Transparent), a!(Transparent)],
            [k!(LShift), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [a!(No),     a!(No),   a!(No),   k!(LGui), a!(Transparent), k!(Space), k!(Enter), a!(Transparent), k!(RAlt), a!(No), a!(No), a!(No)],
        ],
        // Layer 2: SYM
        [
            [k!(Tab),    shifted!(Kc1), shifted!(Kc2), shifted!(Kc3), shifted!(Kc4), shifted!(Kc5), shifted!(Kc6), shifted!(Kc7), k!(KpAsterisk), shifted!(Kc9), shifted!(Kc0), k!(Backspace)],
            [k!(LCtrl),  a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), k!(Minus), k!(Equal), k!(LeftBracket), k!(RightBracket), k!(Backslash), k!(Grave)],
            [k!(LShift), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), shifted!(Minus), shifted!(Equal), shifted!(LeftBracket), shifted!(RightBracket), shifted!(Backslash), shifted!(Grave)],
            [a!(No),     a!(No), a!(No), k!(LGui), a!(Transparent), k!(Space), k!(Enter), a!(Transparent), k!(RAlt), a!(No), a!(No), a!(No)],
        ],
        // Layer 3: ADJ (F-keys, media; matches stock toucan.keymap without unauthorized bindings)
        [
            [a!(Transparent), a!(Transparent), k!(F7), k!(F8), k!(F9), k!(F12), k!(AudioVolDown), k!(AudioMute), k!(AudioVolUp), a!(Transparent), a!(Transparent), k!(Backspace)],
            [k!(LCtrl),       a!(Transparent), k!(F4), k!(F5), k!(F6), k!(F11), a!(Transparent),  a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [k!(LShift),      a!(Transparent), k!(F1), k!(F2), k!(F3), k!(F10), a!(Transparent),  a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent), a!(Transparent)],
            [a!(No),          a!(No), a!(No), k!(LGui), LOWER, k!(Space), k!(Enter), UPPER, k!(RAlt), a!(No), a!(No), a!(No)],
        ],
        // Layer 4: MOU (auto-activated by TouchGesture::Touch while touching the TPS43)
        [
            [a!(Transparent); COL],
            [a!(Transparent); COL],
            [a!(Transparent); COL],
            [a!(No), a!(No), a!(No), k!(MouseBtn3), k!(MouseBtn1), k!(MouseBtn2), k!(MouseBtn1), k!(MouseBtn2), k!(MouseBtn3), a!(No), a!(No), a!(No)],
        ],
    ]
}

/// Default Toucan 2 touchpad gesture map.
///
/// - `Touch`: momentarily activates MOU layer (4) while touching (released on scroll).
/// - `Tap` / `Hold`: left click / drag.
/// - `TwoFingerTap`: right click; `TwoFingerDoubleTap`: F19 Smart Zoom marker.
/// - `PinchOut` / `PinchIn`: Ctrl+= / Ctrl+- (swaps to Cmd+= / Cmd+- when CG swap is on).
/// - `ThreeFingerSwipe*`: Ctrl+GUI+Arrows (symmetric under Ctrl/GUI swap, matching `vmk-toucan2/src/cg_swipe.c` macOS mode).
pub const fn get_default_touch_map() -> [[TouchAction; NUM_TOUCHPAD]; NUM_LAYER] {
    let base = TouchAction::new()
        .with(TouchGesture::Touch, mo!(4))
        .with(TouchGesture::Tap, k!(MouseBtn1))
        .with(TouchGesture::Hold, k!(MouseBtn1))
        .with(TouchGesture::TwoFingerTap, k!(MouseBtn2))
        .with(TouchGesture::TwoFingerDoubleTap, k!(F19))
        .with(TouchGesture::ThreeFingerTap, k!(MouseBtn3))
        .with(TouchGesture::PinchOut, wm!(Equal, ModifierCombination::LCTRL))
        .with(TouchGesture::PinchIn, wm!(Minus, ModifierCombination::LCTRL))
        .with(TouchGesture::ThreeFingerSwipeUp, wm!(Up, CTRL_GUI))
        .with(TouchGesture::ThreeFingerSwipeDown, wm!(Down, CTRL_GUI))
        .with(TouchGesture::ThreeFingerSwipeLeft, wm!(Left, CTRL_GUI))
        .with(TouchGesture::ThreeFingerSwipeRight, wm!(Right, CTRL_GUI));

    [
        [base],
        [TouchAction::transparent()],
        [TouchAction::transparent()],
        [TouchAction::transparent()],
        [TouchAction::transparent()],
    ]
}
