// SPDX-License-Identifier: GPL-3.0-only

use crate::{config::xkb_config_to_wl, input::InputBackendId, state::State};
use smithay::{
    backend::input::{InputBackend, InputEvent},
    input::{
        Seat,
        keyboard::{Keycode, KeymapFileId, ModifiersState},
    },
    wayland::{
        input_method::InputMethodSeat,
        virtual_keyboard::{
            VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler,
            VirtualKeyboardSpecialEvent,
        },
    },
};
use std::{any::Any, cell::RefCell};
use tracing::error;

#[derive(Default)]
struct SeatVirtualKeyboardData {
    active_virtual_keyboard_keymap: RefCell<Option<KeymapFileId>>,
}

// Clear stored virtual keyboard keymap, before updating keyboard's keymap
pub fn clear_active_virtual_keyboard_keymap(seat: &Seat<State>) {
    let data = seat
        .user_data()
        .get_or_insert(SeatVirtualKeyboardData::default);
    *data.active_virtual_keyboard_keymap.borrow_mut() = None;
}

pub fn should_bypass_grab<B: InputBackend>(seat: &Seat<State>, device: &B::Device) -> bool
where
    <B as InputBackend>::Device: 'static,
{
    if let Some(device) = <dyn Any>::downcast_ref::<VirtualKeyboardDevice>(device) {
        seat.input_method().keyboard_grab_client() == device.client()
    } else {
        false
    }
}

pub fn update_virtual_keyboard_keymap<B: InputBackend>(
    state: &mut State,
    seat: &Seat<State>,
    device: &B::Device,
    keycode: Keycode,
) where
    <B as InputBackend>::Device: 'static,
{
    // Do not switch keymaps on lock keys: update_xkb_state() replays held
    // keys as fresh presses, which toggles CapsLock/NumLock a second time.
    const CAPSLOCK: u32 = 58 + 8; // evdev keycode + 8
    const NUMLOCK: u32 = 69 + 8;
    if keycode == Keycode::new(CAPSLOCK) || keycode == Keycode::new(NUMLOCK) {
        return;
    }

    let Some(keyboard) = seat.get_keyboard() else {
        return;
    };

    let data = seat
        .user_data()
        .get_or_insert(SeatVirtualKeyboardData::default);

    let virtual_keyboard_keymap =
        <dyn Any>::downcast_ref::<VirtualKeyboardDevice>(device).and_then(|d| d.keymap());

    let mut active_virtual_keyboard_keymap = data.active_virtual_keyboard_keymap.borrow_mut();

    match (virtual_keyboard_keymap, &*active_virtual_keyboard_keymap) {
        // No virtual keyboard keymap is active or required
        (None, None) => {}
        // Same virtual keyboard keymap is already active
        (Some(keymap), Some(active_keymap)) if keymap.id() == *active_keymap => {}
        // Activate new virtual keyboard keymap
        (Some(keymap), _) => {
            let id = keymap.id();
            let old_modifiers = keyboard.modifier_state();
            if let Err(err) = keyboard.set_keymap_from_keymap_file(state, keymap) {
                error!(?err, "Failed to apply virtual keyboard keymap");
            }
            *active_virtual_keyboard_keymap = Some(id);
            restore_locked_modifiers(state, &keyboard, old_modifiers);
        }
        // Restore system keymap from config
        (None, _) => {
            let conf = state.common.config.xkb_config();
            let old_modifiers = keyboard.modifier_state();
            if let Err(err) = keyboard.set_xkb_config(state, xkb_config_to_wl(&conf)) {
                error!(?err, "Failed to load provided xkb config");
            }
            *active_virtual_keyboard_keymap = None;
            restore_locked_modifiers(state, &keyboard, old_modifiers);
        }
    }
}

/// Switching keymaps builds a brand-new XKB state and only replays currently
/// pressed keys, so locked modifiers (CapsLock/NumLock) are silently cleared.
fn restore_locked_modifiers(
    state: &mut State,
    keyboard: &smithay::input::keyboard::KeyboardHandle<State>,
    old: ModifiersState,
) {
    let new = keyboard.modifier_state();
    if old.caps_lock == new.caps_lock && old.num_lock == new.num_lock {
        return;
    }

    let old_masks = old.serialized;
    keyboard.with_xkb_state(state, |mut context| {
        context.set_modifier_mask(
            old_masks.depressed,
            old_masks.latched,
            old_masks.locked,
            old_masks.layout_effective,
        );
    });
}

impl VirtualKeyboardHandler for State {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        if let InputEvent::Special(special) = &event {
            match special {
                // Handled by `update_virtual_keyboard_keymap`
                VirtualKeyboardSpecialEvent::KeymapChanged { device: _ } => {}
                VirtualKeyboardSpecialEvent::Modifiers {
                    device: _,
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    group,
                } => {
                    let Some(keyboard) =
                        self.common.shell.read().seats.last_active().get_keyboard()
                    else {
                        return;
                    };
                    keyboard.with_xkb_state(self, |mut context| {
                        context.set_modifier_mask(
                            *mods_depressed,
                            *mods_latched,
                            *mods_locked,
                            *group,
                        )
                    });
                }
            }
        };
        self.process_input_event(event, InputBackendId::VirtualKeyboard);
    }
}
