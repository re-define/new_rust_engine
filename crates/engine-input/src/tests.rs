use super::{
    InputEvent::{self, *},
    gamepad::{Pad, lift, stick},
    input_keys::*,
    state::{CAPACITY, Inbox, Mixer},
};

fn frame(inbox: &mut Inbox) -> Vec<InputEvent> {
    let mut events = Vec::with_capacity(CAPACITY);
    inbox.take(&mut events);
    events
}

#[test]
fn held_aliases_and_gamepad_share_a_single_release_edge() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Viewport);
    inbox.set_enabled(true);
    let mut mixer = Mixer::default();
    let mut output = Vec::new();
    let pressed = Pad {
        keys: 1 << PAD_A,
        ..Default::default()
    };
    inbox.key(KEY_SPACE, 1, true);
    inbox.key(KEY_SPACE, 1, true);
    inbox.key(KEY_SPACE, 2, true);
    inbox.key(KEY_SPACE, 1, false);
    mixer.submit(frame(&mut inbox), Some(pressed), 0.0, |e| output.push(e));
    inbox.key(KEY_SPACE, 2, false);
    mixer.submit(frame(&mut inbox), Some(pressed), 0.0, |e| output.push(e));
    mixer.submit([], Some(Pad::default()), 0.0, |e| output.push(e));
    assert_eq!(
        output,
        [
            KeyState {
                code: KEY_SPACE,
                pressed: true
            },
            KeyState {
                code: KEY_SPACE,
                pressed: false
            },
        ]
    );
}

#[test]
fn project_buttons_keep_independent_sources_and_never_fire_viewport_shortcuts() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Game);
    inbox.set_enabled(true);
    let mut mixer = Mixer::new(crate::ButtonLayout::Game);
    let pad = Pad {
        keys: (1 << PAD_A) | (1 << PAD_X) | (1 << PAD_Y),
        ..Default::default()
    };
    let mut events = Vec::new();
    let mut pump = |inbox: &mut Inbox, sample| {
        mixer.submit(frame(inbox), sample, 0., |e| events.push(e));
    };
    inbox.key(KEY_SPACE, 1, true);
    inbox.key(KEY_R, 1, true);
    inbox.key(KEY_TOGGLE_TOUR, 1, true);
    pump(&mut inbox, Some(pad));
    // Disconnect releases A and Y independently of their keyboard aliases.
    pump(&mut inbox, Some(Pad::default()));
    inbox.key(KEY_SPACE, 1, false);
    inbox.key(KEY_R, 1, false);
    inbox.key(KEY_TOGGLE_TOUR, 1, false);
    pump(&mut inbox, Some(pad));
    inbox.set_enabled(false);
    pump(&mut inbox, None);
    inbox.set_enabled(true);
    pump(&mut inbox, Some(pad));
    inbox.key(KEY_CTRL, 1, true);
    for _ in 1..CAPACITY {
        inbox.push(Scroll { delta: 1. });
        inbox.push(Pan { dx: 1., dy: 0. });
    }
    pump(&mut inbox, Some(pad));
    let mut expected = Vec::new();
    for (keys, pressed) in [
        (&[KEY_SPACE, KEY_R, KEY_TOGGLE_TOUR][..], true),
        (&[PAD_A, PAD_X, PAD_Y][..], true),
        (&[PAD_A, PAD_X, PAD_Y][..], false),
        (&[KEY_SPACE, KEY_R, KEY_TOGGLE_TOUR][..], false),
        (&[PAD_A, PAD_X, PAD_Y][..], true),
    ] {
        expected.extend(keys.iter().map(|&code| KeyState { code, pressed }));
    }
    expected.extend([Reset, Reset]);
    events.retain(|e| !matches!(e, Scroll { .. } | Pan { .. }));
    assert_eq!(events, expected);
}

#[test]
fn focus_loss_flushes_pending_motion_and_disarms_held_buttons() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Viewport);
    inbox.set_enabled(true);
    let mut mixer = Mixer::default();
    let pad = Pad {
        keys: (1 << PAD_Y) | (1 << PAD_X),
        ..Default::default()
    };
    let mut output = Vec::new();
    mixer.submit([], Some(pad), 0.0, |e| output.push(e));
    inbox.key(KEY_W, 1, true);
    inbox.push(Pan { dx: 5., dy: -3. });
    inbox.set_enabled(false);
    inbox.set_enabled(false);
    mixer.submit(frame(&mut inbox), None, 0.0, |e| output.push(e));
    inbox.set_enabled(true);
    inbox.key(KEY_W, 1, true);
    mixer.submit(frame(&mut inbox), Some(pad), 0.0, |e| output.push(e));
    mixer.submit([], Some(Pad::default()), 0.0, |e| output.push(e));
    mixer.submit([], Some(pad), 0.0, |e| output.push(e));
    assert_eq!(
        output,
        [
            ToggleTour,
            DebugView(255),
            Reset,
            KeyState {
                code: KEY_W,
                pressed: true
            },
            ToggleTour,
            DebugView(255),
        ]
    );
}

#[test]
fn motion_bursts_cannot_evict_key_up_or_cross_a_camera_switch() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Viewport);
    inbox.set_enabled(true);
    inbox.key(KEY_W, 1, true);
    for _ in 0..4096 {
        inbox.push(MouseDelta { dx: 1., dy: -0.5 });
    }
    inbox.key(KEY_W, 1, false);
    inbox.push(ToggleTour);
    inbox.push(MouseDelta { dx: 3., dy: 1. });
    assert_eq!(
        frame(&mut inbox),
        [
            KeyState {
                code: KEY_W,
                pressed: true
            },
            MouseDelta {
                dx: 4096.,
                dy: -2048.
            },
            KeyState {
                code: KEY_W,
                pressed: false
            },
            ToggleTour,
            MouseDelta { dx: 3., dy: 1. },
        ]
    );
}

#[test]
fn stalled_consumer_recovers_held_motion_without_replaying_actions() {
    let mut inbox = Inbox::new(crate::ButtonLayout::Viewport);
    inbox.set_enabled(true);
    inbox.key(KEY_W, 1, true);
    inbox.key(KEY_STEP, 1, true);
    inbox.key(KEY_SHIFT, 1, true);
    for _ in 3..CAPACITY {
        inbox.push(DebugView(3));
    }
    inbox.key(KEY_W, 1, false);
    let mut output = Vec::new();
    Mixer::default().submit(frame(&mut inbox), Some(Pad::default()), 0., |e| {
        output.push(e)
    });
    assert_eq!(
        output,
        [
            Reset,
            KeyState {
                code: KEY_SHIFT,
                pressed: true
            }
        ]
    );
}

#[test]
fn radial_dead_zone_preserves_diagonal_and_trigger_direction() {
    assert_eq!(stick([3000, 4000], 5000), [0., 0.]);
    let [x, y] = stick([i16::MIN, i16::MAX], 7849);
    assert!((x.hypot(y) - 1.).abs() < 1e-6 && x < 0. && y > 0.);
    let [x, y] = stick([9000, 12000], 7849);
    assert!((y / x - 4. / 3.).abs() < 1e-6);
    assert_eq!(lift(9, 30, 30), 0.);
    assert_eq!(lift(255, 0, 30), -1.);
    assert_eq!(lift(255, 255, 30), 0.);
}

#[test]
fn look_integrates_time_and_disconnect_neutralizes_axes_once() {
    let mut mixer = Mixer::default();
    let mut output = Vec::new();
    let pad = Pad {
        movement: [0.25, -0.5],
        lift: 1.,
        look: [1., 0.5],
        ..Default::default()
    };
    for seconds in [0.025, 0.05] {
        mixer.submit([], Some(pad), seconds, |e| output.push(e));
    }
    for _ in 0..2 {
        mixer.submit([], Some(Pad::default()), 0.016, |e| output.push(e));
    }
    assert_eq!(
        output,
        [
            Axes {
                movement: pad.movement,
                lift: 1.
            },
            MouseDelta { dx: 20., dy: -10. },
            MouseDelta { dx: 40., dy: -20. },
            Axes {
                movement: [0., 0.],
                lift: 0.
            },
        ]
    );
}
