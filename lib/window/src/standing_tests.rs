//! The window's state is the compositor's answer, never the client's
//! request.

use super::*;

const WINDOW: u64 = 7;

fn resized(width_px: u32, height_px: u32, state: WindowSizeState) -> WindowEvent {
    WindowEvent::Resized {
        window_id: WINDOW,
        width_px,
        height_px,
        state,
    }
}

const fn focus(focused: bool) -> WindowEvent {
    WindowEvent::Focus {
        window_id: WINDOW,
        focused,
    }
}

const fn shown(shown: bool) -> WindowEvent {
    WindowEvent::Shown {
        window_id: WINDOW,
        shown,
    }
}

const MINIMIZED: WindowEvent = WindowEvent::Minimized { window_id: WINDOW };

#[test]
fn a_new_window_is_restored_with_no_extent_yet() {
    let standing = Standing::new();
    assert_eq!(standing.state(), WindowSizeState::Restored);
    assert_eq!(standing.extent(), None);
    assert!(standing.on_show());
    assert_eq!(Standing::default(), standing);
}

#[test]
fn a_request_is_not_adopted_until_the_compositor_answers() {
    let mut standing = Standing::new();
    assert_eq!(
        standing.request(WindowSizeState::Fullscreen),
        Some(WindowSizeState::Fullscreen)
    );
    assert_eq!(
        standing.state(),
        WindowSizeState::Restored,
        "asking is not being answered"
    );
    standing.hear(&resized(1920, 1080, WindowSizeState::Fullscreen));
    assert_eq!(standing.state(), WindowSizeState::Fullscreen);
    assert_eq!(standing.extent(), Some((1920, 1080)));
}

#[test]
fn asking_for_the_state_the_window_is_already_in_sends_nothing() {
    let mut standing = Standing::new();
    standing.hear(&resized(800, 600, WindowSizeState::Restored));
    assert_eq!(standing.request(WindowSizeState::Restored), None);
    assert_eq!(
        standing.request(WindowSizeState::Maximized),
        Some(WindowSizeState::Maximized)
    );
}

#[test]
fn leaving_fullscreen_returns_to_the_state_it_was_entered_from() {
    let mut standing = Standing::new();
    standing.hear(&resized(1280, 720, WindowSizeState::Maximized));
    assert_eq!(standing.fullscreen_toggle(), WindowSizeState::Fullscreen);
    standing.hear(&resized(1920, 1080, WindowSizeState::Fullscreen));
    assert_eq!(
        standing.fullscreen_toggle(),
        WindowSizeState::Maximized,
        "a maximised window came back restored"
    );

    let mut restored = Standing::new();
    restored.hear(&resized(800, 600, WindowSizeState::Restored));
    restored.hear(&resized(1920, 1080, WindowSizeState::Fullscreen));
    assert_eq!(restored.fullscreen_toggle(), WindowSizeState::Restored);
}

#[test]
fn a_run_of_fullscreen_events_does_not_lose_the_state_to_return_to() {
    let mut standing = Standing::new();
    standing.hear(&resized(1280, 720, WindowSizeState::Maximized));
    // A resize *while* fullscreen — a display mode change, say — must
    // not overwrite where leaving it should land.
    standing.hear(&resized(1920, 1080, WindowSizeState::Fullscreen));
    standing.hear(&resized(2560, 1440, WindowSizeState::Fullscreen));
    assert_eq!(standing.fullscreen_toggle(), WindowSizeState::Maximized);
}

/// Whatever takes a window out of sight, one thing says so, and only being shown again
/// brings it back: a size given meanwhile, as the screen's changes, does not, nor the
/// keyboard, which one under a screensaver may be given.
#[test]
fn a_window_goes_on_only_while_somebody_can_see_it() {
    for hides in [MINIMIZED, shown(false)] {
        let mut standing = Standing::new();
        let hidden = standing.hear(&hides);
        assert!(hidden.on_show && !standing.on_show(), "{hides:?}");
        assert!(!standing.hear(&hides).on_show, "the same twice is one edge");
        let resized = resized(1280, 720, WindowSizeState::Restored);
        for idle in [resized, focus(false), focus(true)] {
            assert!(
                !standing.hear(&idle).on_show && !standing.on_show(),
                "{idle:?}"
            );
        }
        assert!(standing.hear(&shown(true)).on_show && standing.on_show());
    }
}

/// What is held down is let go as the window stops hearing of it: each time the keyboard
/// goes, though the desktop was covered since it came, and as the window leaves the screen
/// with the keyboard still its own.
#[test]
fn what_is_held_is_let_go_as_the_keyboard_or_the_screen_goes() {
    let mut standing = Standing::new();
    let steps = [
        (focus(true), false),
        (shown(false), true),
        (shown(true), false),
        (focus(false), true),
        (MINIMIZED, true),
        (resized(1280, 720, WindowSizeState::Restored), false),
        (shown(true), false),
    ];
    for (event, let_go) in steps {
        assert_eq!(standing.hear(&event).let_go, let_go, "{event:?}");
    }
}
