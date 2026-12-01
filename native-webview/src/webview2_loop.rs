use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Mutex;

use windows_webview::{EnvironmentOptions, WebViewWindow};
use windows_window::Window;

use crate::webview_event::{WebViewIncomingEvent, WebViewOutgoingEvent};

#[link(name = "user32")]
unsafe extern "system" {
    // JNI calls on arbitrary JVM threads -> UI thread
    fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

const WM_APP_USER_EVENT: u32 = 0x8000; // WM_APP

/// Shared between the JNI threads that send events and the event loop thread.
/// Both fields live behind one mutex so that "is the loop running?" and "stash
/// the event for later" cannot interleave with the loop starting up.
struct Dispatcher {
    /// Hidden window that receives the events; `None` while the loop isn't running.
    hwnd: Option<isize>,
    /// An event sent before the loop started; handled as soon as it does.
    early_event: Option<WebViewIncomingEvent>,
}

static DISPATCHER: Mutex<Dispatcher> = Mutex::new(Dispatcher {
    hwnd: None,
    early_event: None,
});

pub fn send_incoming_webview_event(event: WebViewIncomingEvent) {
    let mut dispatcher = DISPATCHER.lock().unwrap();
    if let Some(hwnd) = dispatcher.hwnd {
        let boxed = Box::into_raw(Box::new(event));
        // PostMessageW only queues the message, so holding the lock is fine.
        let ok = unsafe { PostMessageW(hwnd as *mut c_void, WM_APP_USER_EVENT, 0, boxed as isize) };
        if ok == 0 {
            eprintln!("Error posting message to event loop");
            unsafe { drop(Box::from_raw(boxed)) };
        }
    } else {
        eprintln!("Event loop not running");
        dispatcher.early_event = Some(event);
    }
}

/// State of the current webview session.
enum Session {
    Idle,
    /// WebView2 creation is asynchronous. `close_requested` records a Close/Quit
    /// that arrived meanwhile, which `finish_launch` honours.
    Creating {
        close_requested: bool,
    },
    /// The browser and its window. Dropping it closes the webview and destroys the window.
    Open(WebViewWindow),
}

type SharedSession = Rc<RefCell<Session>>;
type JniCallback = Rc<dyn Fn(WebViewOutgoingEvent)>;

pub fn event_loop(jni_callback: impl Fn(WebViewOutgoingEvent) + 'static) {
    // WebView2 requires a COM STA on this thread. Declared first so it is
    // uninitialized last, after every COM object below has been dropped.
    let _apartment = match windows_core::init_sta() {
        Ok(apartment) => apartment,
        Err(e) => return eprintln!("Failed to initialize COM STA: {e}"),
    };

    let jni_callback: JniCallback = Rc::new(jni_callback);
    let session: SharedSession = Rc::new(RefCell::new(Session::Idle));

    // Hidden window that only receives the messages posted by `send_incoming_webview_event`
    let dispatcher = Window::new("WebViewDispatcher")
        .visible(false)
        .quit_on_close(false)
        .on_message({
            let session = session.clone();
            let jni_callback = jni_callback.clone();
            move |_hwnd, message, _wparam, lparam| match message {
                WM_APP_USER_EVENT => {
                    let event = unsafe { *Box::from_raw(lparam as *mut WebViewIncomingEvent) };
                    handle_event(event, &session, &jni_callback);
                    Some(0)
                }
                _ => None,
            }
        })
        .create()
        .expect("failed to create dispatcher window");

    let early_event = {
        let mut shared = DISPATCHER.lock().unwrap();
        shared.hwnd = Some(dispatcher.hwnd() as isize);
        shared.early_event.take()
    };
    if let Some(event) = early_event {
        handle_event(event, &session, &jni_callback);
    }

    // Runs until the browser window is closed by the user, or Close/Quit is received.
    windows_window::run();

    // Session over: clear the dispatcher HWND so a later startEventLoop call
    DISPATCHER.lock().unwrap().hwnd = None;

    let previous = session.replace(Session::Idle);
    drop(previous);
    drop(dispatcher);
}

fn handle_event(event: WebViewIncomingEvent, session: &SharedSession, jni_callback: &JniCallback) {
    match event {
        WebViewIncomingEvent::LaunchWebView(
            url,
            callback_prefix,
            cookies_url,
            data_dir,
            proxy_type,
            proxy_host,
            proxy_port,
        ) => {
            if matches!(*session.borrow(), Session::Creating { .. }) {
                return eprintln!("WebView2 is already being created");
            }

            // Replace any previous session. Dropped here, outside the RefCell borrow.
            let previous = session.replace(Session::Creating {
                close_requested: false,
            });
            drop(previous);

            let mut options = EnvironmentOptions::new().user_data_folder(&data_dir);
            if !proxy_type.is_empty() && !proxy_host.is_empty() && proxy_port != 0 {
                options = options.additional_browser_arguments(format!(
                    "--proxy-server={proxy_type}://{proxy_host}:{proxy_port}"
                ));
            }

            let completed = {
                let session = session.clone();
                let jni_callback = jni_callback.clone();
                move |result: windows_webview::Result<WebViewWindow>| {
                    finish_launch(
                        &session,
                        &jni_callback,
                        result,
                        &url,
                        callback_prefix,
                        cookies_url,
                    );
                }
            };

            // The window, environment and controller are created asynchronously on
            // this thread's message loop; `completed` runs once they are ready.
            if let Err(e) = WebViewWindow::new("WebView")
                .environment_options(options)
                .create(completed)
            {
                *session.borrow_mut() = Session::Idle;
                eprintln!("Failed to start WebView2 creation: {e}");
            }
        }

        WebViewIncomingEvent::Close | WebViewIncomingEvent::Quit => {
            // Nothing to close yet; `finish_launch` handles it once created.
            if let Session::Creating { close_requested } = &mut *session.borrow_mut() {
                *close_requested = true;
                return;
            }

            // Full teardown: end the message loop so `event_loop()` returns
            let previous = session.replace(Session::Idle);
            if let Session::Open(window) = &previous {
                clear_browsing_data(window);
            }
            drop(previous);
            windows_window::quit();
        }
    }
}

/// Completion callback of `WebViewWindow::create`.
fn finish_launch(
    session: &SharedSession,
    jni_callback: &JniCallback,
    result: windows_webview::Result<WebViewWindow>,
    url: &str,
    callback_prefix: String,
    cookies_url: String,
) {
    let close_requested = matches!(
        session.replace(Session::Idle),
        Session::Creating {
            close_requested: true
        }
    );

    let window = match result {
        Ok(window) => window,
        // WebViewWindow has already closed its window, which ends the message loop
        Err(e) => return eprintln!("Failed to create WebView2: {e}"),
    };

    if close_requested {
        // Close/Quit arrived while the webview was being created
        drop(window);
        windows_window::quit();
        return;
    }

    // Like the official `events` sample, the handler owns a clone of the WebView.
    // The host drops its event registrations (and with them this clone) on close.
    let webview = window.webview().clone();
    let jni_callback = jni_callback.clone();
    let registration = match window.webview().on_navigation_starting(move |args| {
        let url = args.uri();
        if !url.starts_with(&callback_prefix) {
            return;
        }
        let _ = args.set_cancel(true);

        let jni_callback = jni_callback.clone();
        let requested = webview.cookie_manager().and_then(|manager| {
            manager.get_cookies(&cookies_url, move |result| {
                let cookies_vec = match result {
                    Ok(cookies) => cookies
                        .iter()
                        .map(|c| format!("{}={}", c.name, c.value))
                        .collect(),
                    Err(e) => {
                        eprintln!("Error getting cookies: {e}");
                        Vec::new()
                    }
                };
                jni_callback(WebViewOutgoingEvent::WebViewCallback(url, cookies_vec));
            })
        });
        if let Err(e) = requested {
            eprintln!("Failed to get cookies: {e}");
        }
    }) {
        Ok(reg) => reg,
        Err(e) => {
            eprintln!("Failed to subscribe to navigation events: {e}");
            drop(window);
            windows_window::quit();
            return;
        }
    };
    // Keep the subscription alive for the life of the window
    window.retain(registration);

    if let Err(e) = window.webview().navigate(url) {
        eprintln!("Failed to navigate: {e}");
    }

    *session.borrow_mut() = Session::Open(window);
}

fn clear_browsing_data(window: &WebViewWindow) {
    if let Ok(profile) = window.webview().profile() {
        let _ = profile.clear_browsing_data_all(|_| {});
    }
}
