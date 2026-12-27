use super::*;
use block2::RcBlock;
use nsh_core::NodeId;
use nsh_platform_macos::{
    native_view,
    objc2_app_kit::{
        NSEvent, NSEventMask, NSEventModifierFlags as Flags, NSEventPhase as Phase,
        NSEventSwipeTrackingOptions as Options, NSTextView, NSView,
    },
};
use objc2::{
    MainThreadMarker,
    rc::Retained,
    runtime::{AnyObject, Bool},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ptr::NonNull,
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Swipe {
    Progress(f32),
    Back,
}

pub(super) fn bind(area: View, s: State, page: Page, previous: Page) -> View {
    let target = element_ref();
    let mounted = signal(None);
    let offset = animated_value(0.);
    let enabled = computed(move || {
        s.visible()
            && !s.quitting.get()
            && !s.palette.get()
            && s.node_menu.with(Option::is_none)
            && commands::available(s)
    });
    effect(move || {
        let Some(node) = mounted.get().filter(|_| enabled.get()) else {
            return;
        };
        // Each mount owns its channel. A late completion after navigation or
        // opening a dialog cannot pop the next page.
        let (tx, mut rx) = watch::channel(Swipe::Progress(0.));
        drop(run_on_main_thread(move || install(node, tx)));
        let handle = spawn(async move {
            while rx.changed().await.is_ok() {
                let update = *rx.borrow_and_update();
                match update {
                    Swipe::Progress(amount) => {
                        offset.set(if reduce_motion() { 0. } else { 24. * amount });
                    }
                    Swipe::Back => {
                        if enabled.get() && s.viewing(page) && s.parent_page() == Some(previous) {
                            s.follow_card(previous);
                        }
                        break;
                    }
                }
            }
        });
        cleanup(move || {
            handle.cancel();
            drop(run_on_main_thread(move || remove(node)));
            offset.set(0.);
        });
    });
    area.element_ref(&target)
        .on_layout(move |_: &Bounds<Points>| mounted.set(target.node()))
        .bind_translate_x(&offset)
}

// AppKit owns the event monitors on the main thread. NSH sends the install
// and remove tasks in mount order, even when a theme replaces the page.
thread_local! {
    static MONITORS: RefCell<BTreeMap<NodeId, Retained<AnyObject>>> = const { RefCell::new(BTreeMap::new()) };
}

fn remove(node: NodeId) {
    if let Some(token) = MONITORS.with_borrow_mut(|monitors| monitors.remove(&node)) {
        // SAFETY: this token was returned by addLocalMonitor and is removed once.
        unsafe { NSEvent::removeMonitor(&token) };
    }
}

fn install(node: NodeId, tx: watch::Sender<Swipe>) {
    let Some(area) = MainThreadMarker::new().and_then(|mtm| native_view(mtm, node)) else {
        return;
    };
    let handler = RcBlock::new(move |ptr: NonNull<NSEvent>| {
        // SAFETY: AppKit supplies a live scroll event for this callback.
        let event = unsafe { ptr.as_ref() };
        if tx.is_closed() || !starts_back(event, &area) {
            return ptr.as_ptr();
        }
        let track = RcBlock::new(tracking_handler(tx.clone()));
        event.trackSwipeEventWithOptions_dampenAmountThresholdMin_max_usingHandler(
            Options::LockDirection | Options::ClampGestureAmount,
            0.,
            1.,
            &track,
        );
        std::ptr::null_mut()
    });
    // SAFETY: the monitor returns the supplied event or null for a tracked swipe.
    let token = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::ScrollWheel, &handler)
    };
    if let Some(token) = token
        && let Some(old) = MONITORS.with_borrow_mut(|monitors| monitors.insert(node, token))
    {
        // SAFETY: displaced token was returned by addLocalMonitor and has not been removed.
        unsafe { NSEvent::removeMonitor(&old) };
    }
}

fn tracking_handler(tx: watch::Sender<Swipe>) -> impl Fn(f64, Phase, Bool, NonNull<Bool>) {
    let cancelled = Cell::new(false);
    move |amount, phase, done, _| {
        // AppKit keeps reporting progress after cancellation, until it settles.
        if phase == Phase::Cancelled {
            cancelled.set(true);
        }
        let update = if !done.as_bool() {
            Swipe::Progress(amount as f32)
        } else if !cancelled.get() && amount > 0.5 {
            Swipe::Back
        } else {
            Swipe::Progress(0.)
        };
        let _ = tx.send(update);
    }
}

fn right_swipe(phase: Phase, momentum: Phase, dx: f64, dy: f64) -> bool {
    phase == Phase::Began && momentum.is_empty() && dx > 2. * dy.abs()
}

fn starts_back(event: &NSEvent, area: &NSView) -> bool {
    if !event.hasPreciseScrollingDeltas()
        || !right_swipe(
            event.phase(),
            event.momentumPhase(),
            event.scrollingDeltaX(),
            event.scrollingDeltaY(),
        )
        || event
            .modifierFlags()
            .intersects(Flags::Shift | Flags::Control | Flags::Option | Flags::Command)
        || !NSEvent::isSwipeTrackingFromScrollEventsEnabled()
    {
        return false;
    }
    let Some(window) = area.window() else {
        return false;
    };
    window.isKeyWindow()
        && window.windowNumber() == event.windowNumber()
        && !window.firstResponder().is_some_and(|r| {
            r.downcast_ref::<NSTextView>()
                .is_some_and(|v| v.isEditable())
        })
        && area.mouse_inRect(
            area.convertPoint_fromView(event.locationInWindow(), None),
            area.visibleRect(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_horizontal_right_swipe_starts_tracking() {
        assert!(right_swipe(Phase::Began, Phase::None, 8., -1.));
        for (dx, dy) in [(-8., 0.), (0., 8.), (2., -8.), (4., 3.), (0., 0.)] {
            assert!(!right_swipe(Phase::Began, Phase::None, dx, dy));
        }
        assert!(!right_swipe(Phase::Changed, Phase::None, 8., 0.));
        assert!(!right_swipe(Phase::Began, Phase::Changed, 8., 0.));
    }

    #[test]
    fn only_a_completed_swipe_returns_to_the_parent() {
        let (tx, rx) = watch::channel(Swipe::Progress(0.));
        let mut stop = Bool::NO;
        let stop = NonNull::from(&mut stop);
        let track = tracking_handler(tx.clone());
        track(0.75, Phase::Changed, Bool::NO, stop);
        assert_eq!(*rx.borrow(), Swipe::Progress(0.75));
        track(0.75, Phase::Cancelled, Bool::NO, stop);
        track(0., Phase::None, Bool::YES, stop);
        assert_eq!(*rx.borrow(), Swipe::Progress(0.));
        let track = tracking_handler(tx);
        track(0.75, Phase::Ended, Bool::NO, stop);
        assert_eq!(*rx.borrow(), Swipe::Progress(0.75));
        track(1., Phase::None, Bool::YES, stop);
        assert_eq!(*rx.borrow(), Swipe::Back);
    }
}
