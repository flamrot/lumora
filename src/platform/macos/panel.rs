//! A small floating window for the overlay and on-screen notices: borderless,
//! see-through, click-through, never takes focus, above other windows on every
//! Space (fullscreen apps included). Its content is drawn by a plain `fn`.
//! Main thread only.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSPanel,
    NSAttributedStringNSStringDrawing, NSPopUpMenuWindowLevel, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSPoint, NSRect, NSSize, NSString};

pub struct Ivars {
    paint: fn(NSSize),
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "LumoraPaintView"]
    #[ivars = Ivars]
    struct PaintView;

    impl PaintView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            (self.ivars().paint)(self.bounds().size);
        }

        /// Top-left origin, like the Windows drawing code this mirrors.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

/// A hidden panel whose content `paint` draws (given the content size).
pub fn new(mtm: MainThreadMarker, paint: fn(NSSize)) -> Retained<NSPanel> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 40.0));
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<NSPanel> = unsafe {
        msg_send![NSPanel::alloc(mtm), initWithContentRect: rect, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
    };
    let view = PaintView::alloc(mtm).set_ivars(Ivars { paint });
    let view: Retained<PaintView> = unsafe { msg_send![super(view), initWithFrame: rect] };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    panel.setHidesOnDeactivate(false);
    panel.setFloatingPanel(true);
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setContentView(Some(&view));
    panel
}

pub fn color((r, g, b): (u8, u8, u8)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0)
}

/// `s` in this font and colour, ready to measure (`.size()`) and draw.
pub fn text(s: &str, font: &NSFont, rgb: (u8, u8, u8)) -> Retained<NSAttributedString> {
    let color = color(rgb);
    let (f, c): (&AnyObject, &AnyObject) = (font, &color);
    let attrs = unsafe { NSDictionary::from_slices(&[NSFontAttributeName, NSForegroundColorAttributeName], &[f, c]) };
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(s), &attrs) }
}

pub fn draw(s: &NSAttributedString, x: f64, y: f64) {
    s.drawAtPoint(NSPoint::new(x, y));
}

/// Fill the content as a rounded box and clip later drawing to it.
pub fn rounded_background(size: NSSize, radius: f64, rgb: (u8, u8, u8)) {
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::new(0.0, 0.0), size), radius, radius);
    color(rgb).setFill();
    path.fill();
    path.addClip();
}
