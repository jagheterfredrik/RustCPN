//! iOS glue that winit 0.30 lacks.

use objc2::declare::ClassBuilder;
use objc2::runtime::{AnyObject, AnyProtocol, Sel};
use objc2::{class, msg_send, sel};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Puts winit's UIWindow into the app's window scene. Apps built with a
/// recent SDK must use the scene lifecycle (Info.plist declares a scene), and
/// a window outside a scene is never shown. Returns true once it is in one;
/// false while no scene is connected yet (try again later).
pub fn attach_to_scene(window: &winit::window::Window) -> bool {
    let Ok(h) = window.window_handle() else { return false };
    let RawWindowHandle::UiKit(h) = h.as_raw() else { return true };
    // SAFETY: `ui_view` is winit's live UIView (the handle borrows the
    // window). Every message is a UIKit selector sent with its documented
    // argument and return types, on the main thread (winit calls us there),
    // and each object returned is checked for nil before it is used.
    unsafe {
        let view = h.ui_view.as_ptr() as *mut AnyObject;
        let win: *mut AnyObject = msg_send![view, window];
        if win.is_null() {
            return false;
        }
        let scene: *mut AnyObject = msg_send![win, windowScene];
        if !scene.is_null() {
            return true;
        }
        let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
        let scenes: *mut AnyObject = msg_send![app, connectedScenes];
        let scene: *mut AnyObject = msg_send![scenes, anyObject];
        if scene.is_null() {
            return false;
        }
        let _: () = msg_send![win, setWindowScene: scene];
        let _: () = msg_send![win, makeKeyAndVisible];
        true
    }
}

/// Registers `RustCPNSceneDelegate`, the scene delegate Info.plist names.
/// UIKit requires one; the window is put into the scene later, by
/// `attach_to_scene`, as winit creates it on its own. Call before the event
/// loop starts.
pub fn register_scene_delegate() {
    extern "C" fn will_connect(
        _this: *mut AnyObject,
        _cmd: Sel,
        _scene: *mut AnyObject,
        _session: *mut AnyObject,
        _options: *mut AnyObject,
    ) {
    }
    let Some(mut b) = ClassBuilder::new("RustCPNSceneDelegate", class!(UIResponder)) else { return };
    if let Some(p) = AnyProtocol::get("UIWindowSceneDelegate") {
        b.add_protocol(p);
    }
    // SAFETY: `will_connect` is `extern "C"` with the signature the selector
    // `scene:willConnectToSession:options:` has (self, _cmd, three object
    // pointers, void return), and it never touches its arguments.
    unsafe {
        b.add_method(
            sel!(scene:willConnectToSession:options:),
            will_connect as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject),
        );
    }
    b.register();
}
