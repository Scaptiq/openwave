//! A small X11 editor used to exercise the host's real VST3 editor path.
use super::ControllerState;
use std::{
    cell::{Cell, RefCell},
    ffi::{c_void, CStr},
    ptr,
    rc::{Rc, Weak},
};
use vst3::{
    Class, ComPtr, ComRef, ComWrapper,
    Steinberg::{
        Linux::{IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait},
        Vst::IComponentHandlerTrait,
        *,
    },
};
use xcb::{x, XidNew};

const NORMAL: (u16, u16) = (320, 138);
const EXPANDED: (u16, u16) = (384, 186);
const MAXIMUM: (u16, u16) = (800, 600);

pub(super) fn create(controls: Rc<ControllerState>) -> *mut IPlugView {
    let state = Rc::new(EditorState {
        controls,
        frame: RefCell::new(None),
        attachment: RefCell::new(None),
        size: Cell::new(NORMAL),
        view: Cell::new(ptr::null_mut()),
    });
    let Some(view) = ComWrapper::new(FixtureEditor(state.clone())).to_com_ptr::<IPlugView>() else {
        return ptr::null_mut();
    };
    state.view.set(view.as_ptr());
    view.into_raw()
}

struct FixtureEditor(Rc<EditorState>);

struct EditorState {
    controls: Rc<ControllerState>,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
    attachment: RefCell<Option<Attachment>>,
    size: Cell<(u16, u16)>,
    // The timer only holds a Weak reference to this state. The view owner
    // clears this back-pointer before releasing the timer or window.
    view: Cell<*mut IPlugView>,
}

struct Attachment {
    // Unregister the timer before dropping the X connection and its windows.
    _timer: TimerRegistration,
    pane: Pane,
}

impl Drop for FixtureEditor {
    fn drop(&mut self) {
        self.0.view.set(ptr::null_mut());
        self.0.attachment.take();
    }
}

impl Class for FixtureEditor {
    type Interfaces = (IPlugView,);
}

impl IPlugViewTrait for FixtureEditor {
    unsafe fn isPlatformTypeSupported(&self, platform: FIDString) -> tresult {
        if !platform.is_null() && CStr::from_ptr(platform) == c"X11EmbedWindowID" {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn attached(&self, parent: *mut c_void, platform: FIDString) -> tresult {
        if self.isPlatformTypeSupported(platform) != kResultOk
            || self.0.attachment.borrow().is_some()
        {
            return kInvalidArgument;
        }
        let Ok(parent) = u32::try_from(parent as usize) else {
            return kInvalidArgument;
        };
        if parent == 0 {
            return kInvalidArgument;
        }
        let Some(run_loop) = self
            .0
            .frame
            .borrow()
            .as_ref()
            .and_then(|frame| frame.cast())
        else {
            return kResultFalse;
        };
        let Ok(pane) = Pane::new(x::Window::new(parent), self.0.size.get()) else {
            return kResultFalse;
        };
        let Some(timer) = TimerRegistration::new(run_loop, Rc::downgrade(&self.0)) else {
            return kResultFalse;
        };
        self.0.attachment.replace(Some(Attachment {
            _timer: timer,
            pane,
        }));
        kResultOk
    }

    unsafe fn removed(&self) -> tresult {
        self.0.attachment.take();
        kResultOk
    }

    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _key: char16, _code: i16, _modifiers: i16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _key: char16, _code: i16, _modifiers: i16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        let Some(size) = size.as_mut() else {
            return kInvalidArgument;
        };
        *size = rect(self.0.size.get());
        kResultOk
    }

    unsafe fn onSize(&self, size: *mut ViewRect) -> tresult {
        let Some(size) = size.as_ref() else {
            return kInvalidArgument;
        };
        let (width, height) = dimensions(size);
        if !(NORMAL.0 as i32..=MAXIMUM.0 as i32).contains(&width)
            || !(NORMAL.1 as i32..=MAXIMUM.1 as i32).contains(&height)
        {
            return kInvalidArgument;
        }
        let size = (width as u16, height as u16);
        if let Some(attachment) = self.0.attachment.borrow().as_ref() {
            if attachment.pane.resize(size).is_err() {
                return kResultFalse;
            }
        }
        self.0.size.set(size);
        kResultOk
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        if frame.is_null() {
            self.0.attachment.take();
        }
        self.0
            .frame
            .replace(ComRef::from_raw(frame).map(|frame| frame.to_com_ptr()));
        kResultOk
    }

    unsafe fn canResize(&self) -> tresult {
        kResultTrue
    }

    unsafe fn checkSizeConstraint(&self, size: *mut ViewRect) -> tresult {
        let Some(size) = size.as_mut() else {
            return kInvalidArgument;
        };
        let (width, height) = dimensions(size);
        *size = rect((
            width.clamp(NORMAL.0.into(), MAXIMUM.0.into()) as u16,
            height.clamp(NORMAL.1.into(), MAXIMUM.1.into()) as u16,
        ));
        kResultOk
    }
}

fn rect((width, height): (u16, u16)) -> ViewRect {
    ViewRect {
        left: 0,
        top: 0,
        right: width.into(),
        bottom: height.into(),
    }
}

fn dimensions(rect: &ViewRect) -> (i32, i32) {
    (
        rect.right.saturating_sub(rect.left),
        rect.bottom.saturating_sub(rect.top),
    )
}

struct EditorTimer(Weak<EditorState>);

impl Class for EditorTimer {
    type Interfaces = (ITimerHandler,);
}

impl ITimerHandlerTrait for EditorTimer {
    unsafe fn onTimer(&self) {
        if let Some(editor) = self.0.upgrade() {
            editor.service_events();
        }
    }
}

struct TimerRegistration {
    run_loop: ComPtr<IRunLoop>,
    handler: ComPtr<ITimerHandler>,
}

impl TimerRegistration {
    fn new(run_loop: ComPtr<IRunLoop>, editor: Weak<EditorState>) -> Option<Self> {
        let handler = ComWrapper::new(EditorTimer(editor)).to_com_ptr::<ITimerHandler>()?;
        // Poll the XCB queue as well as the socket. XCB can read multiple
        // events in one go while handling a reply.
        if unsafe { run_loop.registerTimer(handler.as_ptr(), 16) } != kResultOk {
            return None;
        }
        Some(Self { run_loop, handler })
    }
}

impl Drop for TimerRegistration {
    fn drop(&mut self) {
        unsafe {
            self.run_loop.unregisterTimer(self.handler.as_ptr());
        }
    }
}

impl EditorState {
    fn service_events(&self) {
        // Keep a burst of window events from starving the worker's audio pump.
        for _ in 0..32 {
            let action = {
                let attachment = self.attachment.borrow();
                let Some(attachment) = attachment.as_ref() else {
                    return;
                };
                let pane = &attachment.pane;
                match pane.connection.poll_for_event() {
                    Ok(Some(xcb::Event::X(x::Event::ButtonRelease(event))))
                        if event.detail() == 1 && event.event() == pane.gain =>
                    {
                        Some(Button::Gain)
                    }
                    Ok(Some(xcb::Event::X(x::Event::ButtonRelease(event))))
                        if event.detail() == 1 && event.event() == pane.resize =>
                    {
                        Some(Button::Resize)
                    }
                    Ok(Some(xcb::Event::X(x::Event::Expose(event)))) => {
                        pane.draw(event.window(), self.controls.gain.get());
                        None
                    }
                    Ok(Some(_)) => None,
                    Ok(None) | Err(_) => break,
                }
            };
            match action {
                Some(Button::Gain) => self.toggle_gain(),
                Some(Button::Resize) => self.request_resize(),
                None => {}
            }
        }
        if let Some(attachment) = self.attachment.borrow().as_ref() {
            attachment
                .pane
                .draw_gain_if_changed(self.controls.gain.get());
        }
    }

    fn toggle_gain(&self) {
        let Some(handler) = self.controls.handler.borrow().clone() else {
            return;
        };
        let previous = self.controls.gain.get();
        let next = if previous <= 0.25 { 1.0 } else { 0.25 };
        unsafe {
            if handler.beginEdit(0) == kResultOk {
                self.controls.gain.set(next);
                if handler.performEdit(0, next) != kResultOk {
                    self.controls.gain.set(previous);
                }
                handler.endEdit(0);
            }
        }
    }

    fn request_resize(&self) {
        let Some(frame) = self.frame.borrow().clone() else {
            return;
        };
        let view = self.view.get();
        if view.is_null() {
            return;
        }
        let size = if self.size.get() == NORMAL {
            EXPANDED
        } else {
            NORMAL
        };
        // The host may call onSize from inside resizeView. No RefCell is
        // borrowed here, and all calls stay on the worker's owner thread.
        unsafe { frame.resizeView(view, &mut rect(size)) };
    }
}

enum Button {
    Gain,
    Resize,
}

struct Pane {
    connection: xcb::Connection,
    window: x::Window,
    gain: x::Window,
    resize: x::Window,
    gc: x::Gcontext,
    last_gain: Cell<Option<u64>>,
}

impl Pane {
    fn new(parent: x::Window, size: (u16, u16)) -> xcb::Result<Self> {
        let (connection, screen) = xcb::Connection::connect(None)?;
        let screen = connection.get_setup().roots().nth(screen as usize).unwrap();
        let black = screen.black_pixel();
        let white = screen.white_pixel();
        let window: x::Window = connection.generate_id();
        let gain: x::Window = connection.generate_id();
        let resize: x::Window = connection.generate_id();
        let widgets = [
            (
                window,
                parent,
                0,
                0,
                size,
                0,
                "OpenWave Test Gain Fixture Editor",
            ),
            (gain, window, 16, 60, (130, 28), 1, "OpenWave Fixture Gain"),
            (
                resize,
                window,
                160,
                60,
                (130, 28),
                1,
                "OpenWave Fixture Resize",
            ),
        ];
        let mut pending = Vec::new();
        for (id, parent, left, top, (width, height), border, title) in widgets {
            let mut events = x::EventMask::EXPOSURE;
            if id != window {
                events |= x::EventMask::BUTTON_PRESS | x::EventMask::BUTTON_RELEASE;
            }
            pending.push(connection.send_request_checked(&x::CreateWindow {
                depth: x::COPY_FROM_PARENT as u8,
                wid: id,
                parent,
                x: left,
                y: top,
                width,
                height,
                border_width: border,
                class: x::WindowClass::InputOutput,
                visual: x::COPY_FROM_PARENT,
                value_list: &[
                    x::Cw::BackPixel(white),
                    x::Cw::BorderPixel(black),
                    x::Cw::EventMask(events),
                ],
            }));
            pending.push(connection.send_request_checked(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: id,
                property: x::ATOM_WM_NAME,
                r#type: x::ATOM_STRING,
                data: title.as_bytes(),
            }));
            pending.push(connection.send_request_checked(&x::MapWindow { window: id }));
        }
        let font = connection.generate_id();
        let gc = connection.generate_id();
        pending.push(connection.send_request_checked(&x::OpenFont {
            fid: font,
            name: b"fixed",
        }));
        pending.push(connection.send_request_checked(&x::CreateGc {
            cid: gc,
            drawable: x::Drawable::Window(window),
            value_list: &[
                x::Gc::Foreground(black),
                x::Gc::Background(white),
                x::Gc::Font(font),
            ],
        }));
        pending.push(connection.send_request_checked(&x::CloseFont { font }));
        for request in pending {
            connection.check_request(request)?;
        }
        Ok(Self {
            connection,
            window,
            gain,
            resize,
            gc,
            last_gain: Cell::new(None),
        })
    }

    fn draw(&self, window: x::Window, gain: f64) {
        if window == self.window {
            self.draw_text(window, 16, 33, "OpenWave Test Gain");
        } else if window == self.gain {
            self.connection.send_request(&x::ClearArea {
                exposures: false,
                window,
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            });
            self.draw_text(window, 8, 18, &format!("Gain {:.0}% (click)", gain * 100.0));
            self.last_gain.set(Some(gain.to_bits()));
        } else if window == self.resize {
            self.draw_text(window, 8, 18, "Resize editor");
        }
        let _ = self.connection.flush();
    }

    fn draw_text(&self, window: x::Window, x: i16, y: i16, text: &str) {
        self.connection.send_request(&x::ImageText8 {
            drawable: x::Drawable::Window(window),
            gc: self.gc,
            x,
            y,
            string: text.as_bytes(),
        });
    }

    fn draw_gain_if_changed(&self, gain: f64) {
        if self.last_gain.get() != Some(gain.to_bits()) {
            self.draw(self.gain, gain);
        }
    }

    fn resize(&self, (width, height): (u16, u16)) -> xcb::ConnResult<()> {
        self.connection.send_request(&x::ConfigureWindow {
            window: self.window,
            value_list: &[
                x::ConfigWindow::Width(width.into()),
                x::ConfigWindow::Height(height.into()),
            ],
        });
        self.connection.flush()
    }
}
