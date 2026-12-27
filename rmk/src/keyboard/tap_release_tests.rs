#![cfg(not(feature = "_no_usb"))]

use embassy_time::{Duration, Instant};
use rmk_types::action::{Action, KeyAction};
use rmk_types::connection::UsbState;
use rmk_types::keycode::{HidKeyCode, KeyCode};
use rmk_types::modifier::ModifierCombination;
use rmk_types::morse::{Morse, MorseMode, MorseProfile};

use super::test::{create_test_keyboard, create_test_keyboard_with_config, get_keymap};
use crate::channel::USB_REPORT_CHANNEL;
use crate::config::{BehaviorConfig, Hand, PositionalConfig};
use crate::event::{KeyPos, KeyboardEvent, KeyboardEventSource};
use crate::hid::Report;
use crate::k;
use crate::keyboard::Keyboard;
use crate::keymap::{KeyMap, KeymapData};
use crate::test_support::test_block_on as block_on;

#[test]
fn tap_release_is_non_blocking_and_flushes_before_next_key() {
    crate::test_support::reset_connection_status();
    crate::state::set_ctrl_gui_swap_mask(0);
    crate::state::set_usb_state(UsbState::Configured);
    USB_REPORT_CHANNEL.clear();

    block_on(async {
        let mut behavior = BehaviorConfig::default();
        let _ = behavior.morse.profiles.push(
            MorseProfile::new(Some(false), Some(MorseMode::PermissiveHold), Some(200), Some(200))
                .with_quick_tap_timeout_ms(Some(200)),
        );
        let mut keyboard = create_test_keyboard_with_config(behavior);
        keyboard.keymap.set_action_at(
            KeyboardEventSource::Key(KeyPos { row: 0, col: 1 }),
            0,
            crate::ltp!(1, Space, 0),
        );
        keyboard
            .keymap
            .set_action_at(KeyboardEventSource::Key(KeyPos { row: 1, col: 1 }), 0, k!(Q));

        // Tap LT(1, Space, 0): press, advance 30 ms, release.
        keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(30));
        let tap_resolved_at = Instant::now();
        keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;

        // Resolving the tap yields once inside `send_keyboard_report` (100 us in `test_block_on`),
        // not for the removed 10 ms inline sleep.
        assert!(Instant::now() - tap_resolved_at < Duration::from_millis(1));
        assert!(keyboard.pending_tap_release.is_some());

        let Report::KeyboardReport(space_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Space press report")
        };
        assert_eq!(space_down.keycodes[0], HidKeyCode::Space as u8);
        assert!(USB_REPORT_CHANNEL.try_receive().is_err());

        // Pressing Q 1 ms later flushes Space release first without waiting out 10 ms.
        embassy_time::MockDriver::get().advance(Duration::from_millis(1));
        keyboard.process_inner(KeyboardEvent::key(1, 1, true)).await;
        assert!(Instant::now() - tap_resolved_at < Duration::from_millis(2));
        assert!(keyboard.pending_tap_release.is_none());

        let Report::KeyboardReport(space_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Space release report")
        };
        assert_eq!(space_up.keycodes, [0; 6]);

        let Report::KeyboardReport(q_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Q press report")
        };
        assert_eq!(q_down.keycodes[0], HidKeyCode::Q as u8);

        keyboard.process_inner(KeyboardEvent::key(1, 1, false)).await;
        let Report::KeyboardReport(q_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Q release report")
        };
        assert_eq!(q_up.keycodes, [0; 6]);

        // When idle, the scheduled deadline releases the tap after 10 ms via fire_expired.
        embassy_time::MockDriver::get().advance(Duration::from_millis(250));
        keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(30));
        keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;
        let _ = USB_REPORT_CHANNEL.try_receive().unwrap();
        embassy_time::MockDriver::get().advance(Duration::from_millis(10));
        keyboard.fire_expired().await;
        assert!(keyboard.pending_tap_release.is_none());
        let Report::KeyboardReport(idle_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected scheduled Space release report")
        };
        assert_eq!(idle_up.keycodes, [0; 6]);
    });
}

#[test]
fn key_with_modifier_roll_emits_intermediate_modifier_release_report() {
    crate::test_support::reset_connection_status();
    crate::state::set_ctrl_gui_swap_mask(0);
    crate::state::set_usb_state(UsbState::Configured);
    USB_REPORT_CHANNEL.clear();

    block_on(async {
        let mut keyboard = create_test_keyboard();
        keyboard.keymap.set_action_at(
            KeyboardEventSource::Key(KeyPos { row: 0, col: 0 }),
            0,
            crate::shifted!(Kc9),
        );
        keyboard
            .keymap
            .set_action_at(KeyboardEventSource::Key(KeyPos { row: 0, col: 1 }), 0, k!(Grave));
        keyboard.keymap.set_action_at(
            KeyboardEventSource::Key(KeyPos { row: 0, col: 2 }),
            0,
            crate::shifted!(Kc0),
        );

        // Hold SHIFTED(Kc9) -> ["LShift", "Kc9"].
        keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
        let Report::KeyboardReport(r0) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!()
        };
        assert_eq!(r0.modifier, ModifierCombination::LSHIFT.into_bits());
        assert_eq!(r0.keycodes[0], HidKeyCode::Kc9 as u8);

        // Roll into unshifted Grave -> intermediate ["Kc9"] (mod 0) before ["Kc9", "Grave"].
        keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
        let Report::KeyboardReport(r1) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected intermediate modifier-cleared report")
        };
        assert_eq!(r1.modifier, 0);
        assert_eq!(r1.keycodes[0], HidKeyCode::Kc9 as u8);
        assert_eq!(r1.keycodes[1], 0);

        let Report::KeyboardReport(r2) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected new key press report")
        };
        assert_eq!(r2.modifier, 0);
        assert_eq!(r2.keycodes[0], HidKeyCode::Kc9 as u8);
        assert_eq!(r2.keycodes[1], HidKeyCode::Grave as u8);

        keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 0, false)).await;
        USB_REPORT_CHANNEL.clear();

        // Rolling between two SHIFTED keys keeps LShift without an intermediate drop.
        keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 2, true)).await;
        let Report::KeyboardReport(s0) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!()
        };
        let Report::KeyboardReport(s1) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!()
        };
        assert_eq!(s0.modifier, ModifierCombination::LSHIFT.into_bits());
        assert_eq!(s1.modifier, ModifierCombination::LSHIFT.into_bits());
        assert_eq!(&s1.keycodes[..2], &[HidKeyCode::Kc9 as u8, HidKeyCode::Kc0 as u8]);
        assert!(USB_REPORT_CHANNEL.try_receive().is_err());
    });
}

#[test]
fn osl_consumed_by_pending_tap_release_before_buffered_key_layer_lookup() {
    crate::test_support::reset_connection_status();
    crate::state::set_ctrl_gui_swap_mask(0);
    crate::state::set_usb_state(UsbState::Configured);
    USB_REPORT_CHANNEL.clear();

    block_on(async {
        let mut behavior = BehaviorConfig::default();
        let _ = behavior.morse.profiles.push(
            MorseProfile::new(Some(false), Some(MorseMode::PermissiveHold), Some(200), Some(200))
                .with_quick_tap_timeout_ms(Some(200)),
        );
        let mut keyboard = create_test_keyboard_with_config(behavior);
        let osl_pos = KeyboardEventSource::Key(KeyPos { row: 0, col: 0 });
        let lt_pos = KeyboardEventSource::Key(KeyPos { row: 0, col: 1 });
        keyboard.keymap.set_action_at(osl_pos, 0, crate::osl!(1));
        keyboard.keymap.set_action_at(lt_pos, 0, crate::ltp!(1, Space, 0));
        keyboard.keymap.set_action_at(lt_pos, 1, crate::a!(Transparent));

        // Arm OSL(1), press permissive-hold LT(1, Space, 0) with quick-tap, press (0, 2)
        // (Kc2 on Layer 0, F2 on Layer 1), then release LT before its hold timeout.
        keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 0, false)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(30));
        keyboard.process_inner(KeyboardEvent::key(0, 2, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(30));
        keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;

        let Report::KeyboardReport(space_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Space press report")
        };
        assert_eq!(space_down.keycodes[0], HidKeyCode::Space as u8);

        let Report::KeyboardReport(space_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Space release report")
        };
        assert_eq!(space_up.keycodes, [0; 6]);

        // Space's release consumed OSL(1), so the buffered key resolves on Layer 0 (Kc2), not Layer 1 (F2).
        let Report::KeyboardReport(kc2_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Kc2 press report")
        };
        assert_eq!(kc2_down.keycodes[0], HidKeyCode::Kc2 as u8);

        keyboard.process_inner(KeyboardEvent::key(0, 2, false)).await;
        let Report::KeyboardReport(kc2_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Kc2 release report")
        };
        assert_eq!(kc2_up.keycodes, [0; 6]);
        assert!(USB_REPORT_CHANNEL.try_receive().is_err());
    });
}

#[test]
fn osl_consumed_by_unilateral_tap_before_permissive_hold_layer_lookup() {
    crate::test_support::reset_connection_status();
    crate::state::set_ctrl_gui_swap_mask(0);
    crate::state::set_usb_state(UsbState::Configured);
    USB_REPORT_CHANNEL.clear();

    block_on(async {
        let uni_profile = MorseProfile::new(Some(true), Some(MorseMode::PermissiveHold), Some(200), Some(200));
        let hold_profile = MorseProfile::new(Some(false), Some(MorseMode::PermissiveHold), Some(200), Some(200));
        let tap_z = Action::Key(KeyCode::Hid(HidKeyCode::Z));
        let double_x = Action::Key(KeyCode::Hid(HidKeyCode::X));
        let td = Morse::new_from_vial(tap_z, Action::No, Action::No, double_x, uni_profile);
        let mut behavior = BehaviorConfig::default();
        let _ = behavior.morse.profiles.push(uni_profile);
        let _ = behavior.morse.profiles.push(hold_profile);
        let _ = behavior.morse.morses.push(td);

        let mut hand = [[Hand::Left; 14]; 5];
        for row in &mut hand {
            row[7..].fill(Hand::Right);
        }
        let behavior_ref = Box::leak(Box::new(behavior));
        let per_key_ref = Box::leak(Box::new(PositionalConfig::new(hand)));
        let data_ref = Box::leak(Box::new(KeymapData::new(get_keymap())));
        let keymap = KeyMap::new(data_ref, behavior_ref, per_key_ref).await;
        let keymap_ref = Box::leak(Box::new(keymap));
        let mut keyboard = Keyboard::new(keymap_ref);

        let osl_pos = KeyboardEventSource::Key(KeyPos { row: 0, col: 0 });
        let td_pos = KeyboardEventSource::Key(KeyPos { row: 0, col: 1 });
        let hold_pos = KeyboardEventSource::Key(KeyPos { row: 0, col: 8 });
        keyboard.keymap.set_action_at(osl_pos, 0, crate::osl!(1));
        keyboard.keymap.set_action_at(td_pos, 0, KeyAction::Morse(0));
        keyboard.keymap.set_action_at(td_pos, 1, crate::a!(Transparent));
        keyboard.keymap.set_action_at(hold_pos, 0, crate::thp!(C, D, 1));
        keyboard.keymap.set_action_at(hold_pos, 1, crate::thp!(E, F, 1));

        // Arm OSL(1), tap left-hand TD(0) once so it waits in Released(TAP), press right-hand
        // permissive-hold (0, 8), then tap left-hand (0, 2) (Kc2 on Layer 0, F2 on Layer 1).
        keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 0, false)).await;
        keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(20));
        keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(20));
        keyboard.process_inner(KeyboardEvent::key(0, 8, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(20));
        keyboard.process_inner(KeyboardEvent::key(0, 2, true)).await;
        embassy_time::MockDriver::get().advance(Duration::from_millis(20));
        keyboard.process_inner(KeyboardEvent::key(0, 2, false)).await;

        let Report::KeyboardReport(z_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Z press report")
        };
        assert_eq!(z_down.keycodes[0], HidKeyCode::Z as u8);

        let Report::KeyboardReport(z_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected Z release report")
        };
        assert_eq!(z_up.keycodes, [0; 6]);

        // Z's release consumed OSL(1) before (0, 8)'s layer lookup, so (0, 8) holds Layer 0's D, not Layer 1's F.
        let Report::KeyboardReport(d_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected D hold report")
        };
        assert_eq!(d_down.keycodes[0], HidKeyCode::D as u8);

        let Report::KeyboardReport(kc2_down) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected D + Kc2 report")
        };
        assert_eq!(&kc2_down.keycodes[..2], &[HidKeyCode::D as u8, HidKeyCode::Kc2 as u8]);

        let Report::KeyboardReport(kc2_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected D held after Kc2 release")
        };
        assert_eq!(kc2_up.keycodes[0], HidKeyCode::D as u8);
        assert_eq!(kc2_up.keycodes[1], 0);

        keyboard.process_inner(KeyboardEvent::key(0, 8, false)).await;
        let Report::KeyboardReport(d_up) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
            panic!("expected final release report")
        };
        assert_eq!(d_up.keycodes, [0; 6]);
        assert!(USB_REPORT_CHANNEL.try_receive().is_err());
    });
}
