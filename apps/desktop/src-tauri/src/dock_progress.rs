//! Dock-icon download progress indicator (MOTRIX_REVIEW item 15, Wave 7).
//!
//! AppKit exposes no public progress property on the Dock tile, so the ring is
//! composited by hand. The Dock tile's `contentView` is an `NSImageView` showing
//! the application icon; a custom `NSView` subclass that strokes the progress
//! arc is added as a **subview** on top of it. This mirrors tao's
//! `progress_bar.rs` (an `NSImageView` content view plus a drawing subview) and
//! sindresorhus/DockProgress (icon drawn, progress overlaid), using only the
//! public `NSDockTile.contentView` mechanism — no private API. The subclassing
//! pattern mirrors tao, and objc2 / objc2-app-kit / objc2-core-graphics resolve
//! to the versions tauri and muda already pin, so no new crate versions enter
//! the lockfile.
//!
//! Every entry point must run on the main thread; the Tauri command hops there
//! with `AppHandle::run_on_main_thread`.

use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass as Class, AnyObject as Object, ClassBuilder as ClassDecl, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::{NSApp, NSDockTile, NSGraphicsContext, NSImageView, NSView};
use objc2_core_graphics::CGContext;
use objc2_foundation::{NSPoint, NSRect};

/// Ring thickness as a fraction of the smaller tile dimension.
const RING_WIDTH_FRACTION: f64 = 0.07;
/// Ring inset from the tile edge, as a fraction of the smaller dimension.
const RING_INSET_FRACTION: f64 = 0.035;
/// System-blue progress arc (RGB 0, 122, 255).
const PROGRESS_COLOR: (f64, f64, f64, f64) = (0.0, 0.478, 1.0, 1.0);
/// Subtle dark track under the progress arc.
const TRACK_COLOR: (f64, f64, f64, f64) = (0.0, 0.0, 0.0, 0.22);
/// Sentinel for "cleared" in [`PROGRESS_PERCENT`].
const CLEARED: u32 = u32::MAX;

/// Aggregate progress in hundredths of a percent (0..=10_000), or [`CLEARED`].
///
/// Written by [`set`] and read by the `drawRect:` callback, both main-thread
/// only; the atomic keeps the static `Sync` without a `static mut`.
static PROGRESS_PERCENT: AtomicU32 = AtomicU32::new(CLEARED);

struct RingViewClass(&'static Class);

// SAFETY: the class pointer is registered once and only read afterwards, from
// the main thread that created it.
unsafe impl Send for RingViewClass {}
unsafe impl Sync for RingViewClass {}

static RING_VIEW_CLASS: LazyLock<RingViewClass> = LazyLock::new(|| unsafe {
    let superclass = class!(NSView);
    let mut decl = ClassDecl::new(c"NexumDockRingView", superclass)
        .expect("NexumDockRingView does not collide with an existing class");
    decl.add_method(sel!(drawRect:), draw_rect as extern "C" fn(_, _, _));
    RingViewClass(decl.register())
});

thread_local! {
    /// The Dock tile's content view (an `NSImageView` with the app icon) and the
    /// ring subview drawn over it, reused across progress updates.
    static DOCK_VIEWS: RefCell<Option<(Retained<NSImageView>, Retained<NSView>)>> =
        const { RefCell::new(None) };
}

/// Shows `Some(progress)` (0.0–1.0) as a ring over the Dock icon, or clears the
/// tile with `None`. Main thread only.
pub fn set(progress: Option<f64>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let tile = NSApp(mtm).dockTile();
    match progress {
        None => {
            PROGRESS_PERCENT.store(CLEARED, Ordering::Relaxed);
            tile.setContentView(None);
            tile.display();
        }
        Some(value) => {
            // Defensive: the frontend's aggregation never emits a non-finite
            // value, and a NaN would otherwise saturate to a bogus 0% ring.
            if !value.is_finite() {
                return;
            }
            let percent = (value.clamp(0.0, 1.0) * 10_000.0).round() as u32;
            PROGRESS_PERCENT.store(percent, Ordering::Relaxed);
            // Best-effort: without the app icon or a valid ring view there is
            // nothing to composite, so skip this update rather than panic.
            let Some((content, ring)) = dock_views(&tile, mtm) else {
                return;
            };
            ring.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), tile.size()));
            // The Dock tile owns a default icon content view from process start,
            // so ours must be installed unconditionally — installing only when
            // none exists would never show the ring. Re-installing the same view
            // on later updates is harmless.
            tile.setContentView(Some(&content));
            // Mark the ring dirty and flush the tile — the same mechanism tao's
            // progress_bar.rs relies on after changing the indicator value.
            ring.setNeedsDisplay(true);
            tile.display();
        }
    }
}

/// Returns the cached `(image content view, ring subview)`, building both on
/// first use, or `None` when the application icon or the ring view cannot be
/// obtained — best-effort, so the caller skips the update rather than panicking.
/// The content view shows the application icon; the ring is a transparent
/// custom view added on top of it.
fn dock_views(
    tile: &NSDockTile,
    mtm: MainThreadMarker,
) -> Option<(Retained<NSImageView>, Retained<NSView>)> {
    DOCK_VIEWS.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(existing) = slot.as_ref() {
            return Some((existing.0.clone(), existing.1.clone()));
        }
        let icon = NSApp(mtm).applicationIconImage()?;
        let content: Retained<NSImageView> = NSImageView::imageViewWithImage(&icon, mtm);
        content.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), tile.size()));

        let class = RING_VIEW_CLASS.0;
        let allocated: *mut Object = unsafe { msg_send![class, alloc] };
        let initialized: *mut Object = unsafe { msg_send![allocated, init] };
        if initialized.is_null() {
            return None;
        }
        let ring = (unsafe { Retained::from_raw(initialized.cast::<NSView>()) })?;
        ring.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), tile.size()));
        content.addSubview(&ring);

        *slot = Some((content.clone(), ring.clone()));
        Some((content, ring))
    })
}

extern "C" fn draw_rect(this: &Object, _sel: Sel, rect: NSRect) {
    let _ = this;
    let percent = PROGRESS_PERCENT.load(Ordering::Relaxed);
    if percent == CLEARED {
        return;
    }
    let width = rect.size.width;
    let height = rect.size.height;
    let side = width.min(height);
    // AppKit may hand drawRect: a transient invalid rect (observed as
    // f64::MAX during tile transitions); skip anything non-finite or absurd.
    if !side.is_finite() || side <= 0.0 || side > 4096.0 {
        return;
    }
    let Some(graphics) = NSGraphicsContext::currentContext() else {
        return;
    };
    let context = graphics.CGContext();
    let line_width = side * RING_WIDTH_FRACTION;
    let inset = side * RING_INSET_FRACTION;
    let radius = side / 2.0 - inset - line_width / 2.0;
    if radius <= 0.0 {
        return;
    }
    let center_x = width / 2.0;
    let center_y = height / 2.0;
    let progress = f64::from(percent) / 10_000.0;
    // Full-circle track.
    stroke_arc(
        &context,
        center_x,
        center_y,
        radius,
        0.0,
        std::f64::consts::TAU,
        0,
        line_width,
        TRACK_COLOR,
    );
    // Progress arc starting at 12 o'clock, sweeping clockwise.
    let start = std::f64::consts::FRAC_PI_2;
    stroke_arc(
        &context,
        center_x,
        center_y,
        radius,
        start,
        start - std::f64::consts::TAU * progress,
        1,
        line_width,
        PROGRESS_COLOR,
    );
}

#[allow(clippy::too_many_arguments)]
fn stroke_arc(
    context: &CGContext,
    center_x: f64,
    center_y: f64,
    radius: f64,
    start_angle: f64,
    end_angle: f64,
    clockwise: std::os::raw::c_int,
    line_width: f64,
    color: (f64, f64, f64, f64),
) {
    CGContext::set_rgb_stroke_color(Some(context), color.0, color.1, color.2, color.3);
    CGContext::set_line_width(Some(context), line_width);
    CGContext::begin_path(Some(context));
    CGContext::add_arc(
        Some(context),
        center_x,
        center_y,
        radius,
        start_angle,
        end_angle,
        clockwise,
    );
    CGContext::stroke_path(Some(context));
}
