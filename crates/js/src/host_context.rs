//! Per-browser host settings and page outputs shared with its JavaScript worker.
//!
//! A thread-local handle routes legacy host primitives to the current session. The data itself
//! belongs to the browser, not a thread: engine and JS workers share the same context explicitly.
use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct HostContext(Arc<Mutex<HostData>>);

pub enum FontSource {
    Urls(Vec<String>),
    Bytes(Vec<u8>),
}

pub enum FontAction {
    Load {
        id: usize,
        family: String,
        weight: (u16, u16),
        source: FontSource,
    },
    Activate {
        id: usize,
        active: bool,
    },
}
pub type FontLoader = Arc<dyn Fn(&HostContext, FontAction) -> bool + Send + Sync>;

/// Kind of modal browser dialog initiated by page script or navigation (`beforeunload`).
#[derive(Clone, Debug)]
pub enum DialogKind {
    Alert(String),
    Confirm(String),
    Prompt {
        message: String,
        default_value: String,
    },
    BeforeUnload {
        is_reload: bool,
    },
}

/// Answer returned by an embedder [`DialogHandler`].
#[derive(Clone, Debug, Default)]
pub struct DialogAnswer {
    pub accept: bool,
    pub text: String,
}

pub type DialogHandler = Arc<dyn Fn(DialogKind) -> DialogAnswer + Send + Sync>;

/// Web permission categories queryable via `navigator.permissions` or prompted on API use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionKind {
    Geolocation,
    Camera,
    Microphone,
    Notifications,
}

/// Resolution of a web permission check or interactive prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionStatus {
    Granted,
    Denied,
    Prompt,
}

/// Callback checking (and when `prompt` is true, optionally asking the user for) a web permission
/// for `(kind, origin, prompt)`.
pub type PermissionHandler =
    Arc<dyn Fn(PermissionKind, &str, bool) -> PermissionStatus + Send + Sync>;

/// Remote client geolocation reading supplied by the embedder (never host OS location).
#[derive(Clone, Copy, Debug)]
pub struct GeolocationFix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    pub heading: Option<f64>,
    pub speed: Option<f64>,
    pub timestamp_ms: f64,
}

/// Process-private clipboard bridge for `navigator.clipboard.readText` / `writeText`.
pub trait ClipboardBridge: Send + Sync {
    fn read_text(&self) -> Option<String>;
    fn write_text(&self, text: &str);
}

pub type FullscreenHandler = Arc<dyn Fn(bool) + Send + Sync>;
pub type PrintHandler = Arc<dyn Fn() + Send + Sync>;
pub type PageBridgeHandler = Arc<dyn Fn(String) + Send + Sync>;

/// Credentials captured by trusted Rust form-submission code (outside page JS).
#[derive(Clone, Debug)]
pub struct CredSaveEvent {
    pub origin: String,
    pub username: String,
    pub password: String,
}

pub type CredSaveHandler = Arc<dyn Fn(CredSaveEvent) + Send + Sync>;

/// Handle returned when a page opens a remote camera/microphone stream via `getUserMedia`.
#[derive(Clone, Debug)]
pub struct MediaStreamGrant {
    pub stream_id: u64,
    pub video: bool,
    pub audio: bool,
    pub video_label: String,
    pub audio_label: String,
}

/// Bridge backing `navigator.mediaDevices.getUserMedia` and `enumerateDevices`.
pub trait MediaDeviceBridge: Send + Sync {
    fn open_stream(&self, origin: &str, video: bool, audio: bool)
        -> Result<MediaStreamGrant, String>;
    fn stop_stream(&self, stream_id: u64);
    /// `(kind, device_id, label)` triples (`"videoinput"` / `"audioinput"`).
    fn enumerate_devices(&self) -> Vec<(String, String, String)>;
}

/// Bridge backing `navigator.credentials.create` / `get` and
/// `PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable`.
pub trait WebAuthnBridge: Send + Sync {
    fn is_platform_available(&self) -> bool;
    fn create(&self, origin: &str, options_json: &str) -> Result<String, String>;
    fn get(&self, origin: &str, options_json: &str) -> Result<String, String>;
}

pub(crate) fn font_action(action: FontAction) -> bool {
    let loader = with_data(|d| d.font_loader.clone());
    loader.is_some_and(|load| load(&HostContext::current(), action))
}

struct HostData {
    script_prompt: Option<crate::ScriptPrompt>,
    dialog_handler: Option<DialogHandler>,
    permission_handler: Option<PermissionHandler>,
    geolocation: Option<GeolocationFix>,
    clipboard_bridge: Option<Arc<dyn ClipboardBridge>>,
    fullscreen_handler: Option<FullscreenHandler>,
    print_handler: Option<PrintHandler>,
    page_bridge_handler: Option<PageBridgeHandler>,
    cred_save_handler: Option<CredSaveHandler>,
    media_device_bridge: Option<Arc<dyn MediaDeviceBridge>>,
    webauthn_bridge: Option<Arc<dyn WebAuthnBridge>>,
    font_loader: Option<FontLoader>,
    execution: crate::ExecutionControl,
    spare: Option<crate::session::Spare>,
    shutdown: bool,
    defer_startup_tasks: bool,
    metrics: (u32, u32, f32),
    window_position: Arc<Mutex<(i32, i32)>>,
    dark: bool,
    reduced_motion: bool,
    contrast: style::ContrastPreference,
    forced_colors: bool,
    languages: Vec<String>,
    timezone: Option<String>,
    idle_state: (bool, bool),
    isolated: bool,
    response_size: u32,
    selection: Option<(usize, u32, usize, u32)>,
    highlights: Vec<(usize, String)>,
    manual_scroll_restoration: bool,
    scroll_x: Option<f32>,
    scroll: Option<f32>,
    history_position: (usize, usize),
    history_changes: Option<Vec<(String, bool)>>,
    navigation: Option<(String, bool, Option<String>)>,
    blank_link: Option<String>,
    new_tab: Option<String>,
    interaction: (Option<usize>, Option<usize>),
    revision: u64,
    font: Option<Arc<fontdue::Font>>,
    page_measurer: Option<Arc<dyn layout::TextMeasurer + Send + Sync>>,
}

impl Default for HostContext {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(HostData {
            script_prompt: None,
            dialog_handler: None,
            permission_handler: None,
            geolocation: None,
            clipboard_bridge: None,
            fullscreen_handler: None,
            print_handler: None,
            page_bridge_handler: None,
            cred_save_handler: None,
            media_device_bridge: None,
            webauthn_bridge: None,
            execution: crate::ExecutionControl::default(),
            spare: None,
            shutdown: false,
            defer_startup_tasks: false,
            metrics: (1200, 780, 2.0),
            window_position: Arc::default(),
            dark: false,
            reduced_motion: false,
            contrast: style::ContrastPreference::NoPreference,
            forced_colors: false,
            languages: vec!["en-US".to_string(), "en".to_string()],
            timezone: None,
            idle_state: (true, true),
            isolated: false,
            response_size: 0,
            selection: None,
            highlights: Vec::new(),
            manual_scroll_restoration: false,
            scroll_x: None,
            scroll: None,
            navigation: None,
            blank_link: None,
            new_tab: None,
            history_position: (0, 1),
            history_changes: None,
            interaction: (None, None),
            revision: 0,
            font: None,
            page_measurer: None,
            font_loader: None,
        })))
    }
}

thread_local! {
    static CURRENT: RefCell<HostContext> = RefCell::new(HostContext::default());
}

/// Restores the caller's context on this thread, including on unwind.
#[must_use]
pub struct HostContextGuard {
    previous: HostContext,
    _thread_bound: PhantomData<Rc<()>>,
}

impl HostContext {
    pub fn set_script_prompt(&self, prompt: crate::ScriptPrompt) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .script_prompt = Some(prompt);
    }
    pub(crate) fn script_prompt(&self) -> Option<crate::ScriptPrompt> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .script_prompt
            .clone()
    }

    pub fn set_dialog_handler(&self, handler: Option<DialogHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dialog_handler = handler;
    }

    pub fn set_permission_handler(&self, handler: Option<PermissionHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .permission_handler = handler;
    }

    pub fn set_geolocation(&self, fix: Option<GeolocationFix>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .geolocation = fix;
    }

    pub fn set_clipboard_bridge(&self, bridge: Option<Arc<dyn ClipboardBridge>>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clipboard_bridge = bridge;
    }

    pub fn set_fullscreen_handler(&self, handler: Option<FullscreenHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fullscreen_handler = handler;
    }

    pub fn set_print_handler(&self, handler: Option<PrintHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .print_handler = handler;
    }

    pub fn set_page_bridge_handler(&self, handler: Option<PageBridgeHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .page_bridge_handler = handler;
    }

    pub fn set_cred_save_handler(&self, handler: Option<CredSaveHandler>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cred_save_handler = handler;
    }

    pub fn set_media_device_bridge(&self, bridge: Option<Arc<dyn MediaDeviceBridge>>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .media_device_bridge = bridge;
    }

    pub fn set_webauthn_bridge(&self, bridge: Option<Arc<dyn WebAuthnBridge>>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .webauthn_bridge = bridge;
    }

    pub fn set_languages(&self, languages: Vec<String>) {
        if languages.is_empty() {
            return;
        }
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .languages = languages;
    }

    pub fn set_timezone(&self, timezone: Option<String>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .timezone = timezone;
    }

    pub fn set_idle_state(&self, user_active: bool, screen_unlocked: bool) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .idle_state = (user_active, screen_unlocked);
    }

    /// The owner schedules live turns and wants the initial snapshot before queued tasks run.
    pub fn defer_startup_tasks(&self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .defer_startup_tasks = true;
    }

    pub(crate) fn startup_tasks_deferred(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .defer_startup_tasks
    }

    /// Subscribe to synchronous history edits. Hosts that do not consume them never queue any.
    pub fn track_history(&self, index: usize, length: usize) {
        let mut data = self.0.lock().unwrap_or_else(|e| e.into_inner());
        data.history_position = (index, length);
        data.history_changes = Some(Vec::new());
    }
    pub fn take_history_changes(&self) -> Vec<(String, bool)> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .history_changes
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub fn set_font_loader(&self, loader: FontLoader) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).font_loader = Some(loader);
    }

    /// Use this document's font selection for synchronous layout. Child
    /// documents have their own font sets and do not inherit this snapshot.
    pub fn set_page_measurer(&self, measurer: Option<Arc<dyn layout::TextMeasurer + Send + Sync>>) {
        let mut data = self.0.lock().unwrap_or_else(|e| e.into_inner());
        data.page_measurer = measurer;
        data.revision += 1;
    }

    /// Share the current document's measurements with the host layout pass.
    pub fn page_measurer(&self) -> Option<Arc<dyn layout::TextMeasurer + Send + Sync>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .page_measurer
            .clone()
    }

    /// A child document shares browser settings and cancellation, but owns its viewport and outputs.
    pub(crate) fn child_viewport(&self, width: u32, height: u32) -> Self {
        let child = Self::default();
        {
            let parent = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut data = child.0.lock().unwrap_or_else(|e| e.into_inner());
            data.execution = parent.execution.clone();
            data.shutdown = parent.shutdown;
            data.metrics = (width.max(1), height.max(1), parent.metrics.2);
            data.window_position = parent.window_position.clone();
            data.dark = parent.dark;
            data.reduced_motion = parent.reduced_motion;
            data.contrast = parent.contrast;
            data.forced_colors = parent.forced_colors;
            data.languages = parent.languages.clone();
            data.timezone = parent.timezone.clone();
            data.idle_state = parent.idle_state;
            data.dialog_handler = parent.dialog_handler.clone();
            data.permission_handler = parent.permission_handler.clone();
            data.geolocation = parent.geolocation;
            data.clipboard_bridge = parent.clipboard_bridge.clone();
            data.fullscreen_handler = parent.fullscreen_handler.clone();
            data.print_handler = parent.print_handler.clone();
            data.page_bridge_handler = parent.page_bridge_handler.clone();
            data.cred_save_handler = parent.cred_save_handler.clone();
            data.media_device_bridge = parent.media_device_bridge.clone();
            data.webauthn_bridge = parent.webauthn_bridge.clone();
            data.isolated = parent.isolated;
            data.font = parent.font.clone();
        }
        child
    }

    /// Current focus shared with this document's script worker.
    pub fn focus_id(&self) -> Option<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interaction
            .1
    }

    /// Pre-initialize a single-use session without granting it access to the current document.
    pub fn prepare_navigation(&self) {
        let mut data = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !data.shutdown
            && data
                .spare
                .as_ref()
                .is_none_or(|spare| spare.handle.is_finished())
        {
            data.spare = crate::session::Spare::prepare();
        }
    }
    pub(crate) fn take_spare(&self) -> Option<crate::session::Spare> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spare
            .take()
    }
    pub fn cancel_execution(&self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .execution
            .cancel();
    }
    /// Permanently stop this browser owner, including sessions created by an in-flight navigation.
    pub fn shutdown_execution(&self) {
        let mut data = self.0.lock().unwrap_or_else(|e| e.into_inner());
        data.shutdown = true;
        data.spare.take();
        data.execution.cancel();
    }
    pub(crate) fn new_execution(&self) -> crate::ExecutionControl {
        let control = crate::ExecutionControl::default();
        let mut data = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if data.shutdown {
            control.cancel();
        }
        data.execution = control.clone();
        control
    }
    pub(crate) fn current() -> Self {
        CURRENT.with(|c| c.borrow().clone())
    }

    pub fn enter(&self) -> HostContextGuard {
        let previous = CURRENT.with(|c| c.replace(self.clone()));
        HostContextGuard {
            previous,
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for HostContextGuard {
    fn drop(&mut self) {
        CURRENT.with(|c| {
            c.replace(self.previous.clone());
        });
    }
}

fn with_data<R>(f: impl FnOnce(&mut HostData) -> R) -> R {
    let context = HostContext::current();
    let mut data = context.0.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut data)
}

pub fn set_response_body_size(bytes: usize) {
    with_data(|d| d.response_size = bytes.min(u32::MAX as usize) as u32);
}
pub(crate) fn response_body_size() -> u32 {
    with_data(|d| d.response_size)
}
pub fn set_cross_origin_isolated(isolated: bool) {
    with_data(|d| d.isolated = isolated);
}
pub(crate) fn cross_origin_isolated() -> bool {
    with_data(|d| d.isolated)
}
pub fn set_active_selection(selection: Option<(usize, u32, usize, u32)>) {
    with_data(|d| d.selection = selection);
}
pub fn active_selection() -> Option<(usize, u32, usize, u32)> {
    with_data(|d| d.selection)
}
pub fn clear_active_highlights() {
    with_data(|d| d.highlights.clear());
}
pub(crate) fn add_active_highlight(node: usize, name: String) {
    with_data(|d| d.highlights.push((node, name)));
}
pub fn active_highlights() -> Vec<(usize, String)> {
    with_data(|d| d.highlights.clone())
}
pub(crate) fn pending_scroll() -> Option<f32> {
    with_data(|d| d.scroll)
}
pub fn manual_scroll_restoration() -> bool {
    with_data(|d| d.manual_scroll_restoration)
}
pub fn set_manual_scroll_restoration(manual: bool) {
    with_data(|d| d.manual_scroll_restoration = manual);
}
pub fn take_pending_scroll_x() -> Option<f32> {
    with_data(|d| d.scroll_x.take())
}
pub(crate) fn set_pending_scroll_x(x: f32) {
    with_data(|d| d.scroll_x = Some(x));
}
pub fn take_pending_scroll() -> Option<f32> {
    with_data(|d| d.scroll.take())
}
pub fn set_pending_scroll(y: f32) {
    with_data(|d| d.scroll = Some(y));
}
/// Limit new tabs to the link under a host-dispatched pointer click.
pub fn set_blank_link(url: Option<String>) {
    with_data(|d| d.blank_link = url);
}
pub(crate) fn activate_blank_link(href: &str) -> bool {
    with_data(|d| {
        if d.blank_link.as_deref() != Some(href) || d.shutdown {
            return false;
        }
        d.new_tab = d.blank_link.take();
        true
    })
}
pub fn take_new_tab_request() -> Option<String> {
    with_data(|d| d.new_tab.take())
}
/// Take a top-level page navigation request: destination and whether to replace history.
pub fn take_pending_navigation() -> Option<(String, bool)> {
    take_navigation_with_body().map(|(url, replace, _)| (url, replace))
}
/// A form body travels with the request, never in session history.
pub fn take_navigation_with_body() -> Option<(String, bool, Option<String>)> {
    with_data(|d| d.navigation.take())
}
pub(crate) fn submit_post(url: String, body: String) {
    with_data(|d| d.navigation = Some((url, false, Some(body))));
}
/// Do not overwrite an outstanding navigation or start another during shutdown.
pub fn queue_stopped_link(url: String) -> bool {
    with_data(|d| {
        if d.shutdown || d.navigation.is_some() || !d.execution.is_cancelled() {
            return false;
        }
        d.navigation = Some((url, false, None));
        true
    })
}
/// Let a navigation already requested by a load handler take precedence.
pub fn queue_document_refresh(url: String) {
    with_data(|d| {
        d.navigation.get_or_insert((url, true, None));
    });
}
pub(crate) fn initial_history_position() -> (usize, usize) {
    with_data(|d| d.history_position)
}
pub(crate) fn record_history_change(url: String, replace: bool) {
    with_data(|d| {
        if let Some(changes) = &mut d.history_changes {
            changes.push((url, replace));
        }
    });
}
pub(crate) fn set_pending_navigation(url: String, replace: bool) {
    with_data(|d| d.navigation = Some((url, replace, None)));
}
// Frames have separate viewports but move with their top-level window.
pub fn set_window_position(x: i32, y: i32) {
    with_data(|d| *d.window_position.lock().unwrap_or_else(|e| e.into_inner()) = (x, y));
}
pub(crate) fn window_position() -> (i32, i32) {
    with_data(|d| *d.window_position.lock().unwrap_or_else(|e| e.into_inner()))
}
pub fn set_device_metrics(width: u32, height: u32, ratio: f32) {
    with_data(|d| {
        let metrics = (width.max(1), height.max(1), ratio.max(0.1));
        if d.metrics != metrics {
            d.metrics = metrics;
            d.revision += 1;
        }
    });
}
pub(crate) fn device_metrics() -> (f64, f64, f64) {
    with_data(|d| (d.metrics.0 as f64, d.metrics.1 as f64, d.metrics.2 as f64))
}
pub fn set_color_scheme_dark(dark: bool) {
    with_data(|d| {
        if d.dark != dark {
            d.dark = dark;
            d.revision += 1;
        }
    });
}
pub(crate) fn color_scheme_dark() -> bool {
    with_data(|d| d.dark)
}
pub fn set_prefers_reduced_motion(reduced: bool) {
    with_data(|d| {
        if d.reduced_motion != reduced {
            d.reduced_motion = reduced;
            d.revision += 1;
        }
    });
}
pub(crate) fn prefers_reduced_motion() -> bool {
    with_data(|d| d.reduced_motion)
}
pub fn set_prefers_contrast(contrast: style::ContrastPreference) {
    with_data(|d| {
        if d.contrast != contrast {
            d.contrast = contrast;
            d.revision += 1;
        }
    });
}
pub(crate) fn prefers_contrast() -> style::ContrastPreference {
    with_data(|d| {
        if d.contrast != style::ContrastPreference::NoPreference {
            d.contrast
        } else if d.forced_colors {
            style::ContrastPreference::Custom
        } else {
            style::ContrastPreference::NoPreference
        }
    })
}
pub fn set_forced_colors(active: bool) {
    with_data(|d| {
        if d.forced_colors != active {
            d.forced_colors = active;
            d.revision += 1;
        }
    });
}
pub(crate) fn forced_colors() -> bool {
    with_data(|d| d.forced_colors)
}
pub(crate) fn dialog_handler() -> Option<DialogHandler> {
    with_data(|d| d.dialog_handler.clone())
}
pub(crate) fn permission_handler() -> Option<PermissionHandler> {
    with_data(|d| d.permission_handler.clone())
}
pub(crate) fn geolocation_fix() -> Option<GeolocationFix> {
    with_data(|d| d.geolocation)
}
pub(crate) fn clipboard_bridge() -> Option<Arc<dyn ClipboardBridge>> {
    with_data(|d| d.clipboard_bridge.clone())
}
pub(crate) fn fullscreen_handler() -> Option<FullscreenHandler> {
    with_data(|d| d.fullscreen_handler.clone())
}
pub(crate) fn print_handler() -> Option<PrintHandler> {
    with_data(|d| d.print_handler.clone())
}
pub(crate) fn page_bridge_handler() -> Option<PageBridgeHandler> {
    with_data(|d| d.page_bridge_handler.clone())
}
pub(crate) fn cred_save_handler() -> Option<CredSaveHandler> {
    with_data(|d| d.cred_save_handler.clone())
}
pub(crate) fn media_device_bridge() -> Option<Arc<dyn MediaDeviceBridge>> {
    with_data(|d| d.media_device_bridge.clone())
}
pub(crate) fn webauthn_bridge() -> Option<Arc<dyn WebAuthnBridge>> {
    with_data(|d| d.webauthn_bridge.clone())
}
pub(crate) fn configured_languages() -> Vec<String> {
    with_data(|d| d.languages.clone())
}
pub(crate) fn configured_timezone() -> Option<String> {
    with_data(|d| d.timezone.clone())
}
pub(crate) fn idle_state() -> (bool, bool) {
    with_data(|d| d.idle_state)
}
pub fn set_interaction_state(hover: Option<usize>, focus: Option<usize>) {
    with_data(|d| {
        if d.interaction != (hover, focus) {
            d.interaction = (hover, focus);
            d.revision += 1;
        }
    });
}
pub(crate) fn set_script_focus(id: Option<usize>) {
    let hover = with_data(|d| d.interaction.0);
    set_interaction_state(hover, id);
    // Selector queries can run before the next layout synchronizes styles.
    style::set_interaction_state(hover, id);
}

pub(crate) fn focused_node() -> Option<usize> {
    with_data(|d| d.interaction.1)
}
pub(crate) fn page_measurer() -> Option<Arc<dyn layout::TextMeasurer + Send + Sync>> {
    with_data(|d| d.page_measurer.clone())
}

/// Install decoded font bytes used by the host painter for synchronous JS geometry queries.
pub fn set_font_data(bytes: Vec<u8>) -> bool {
    let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) else {
        return false;
    };
    set_parsed_font(Arc::new(font));
    true
}

/// Share the painter's immutable font for synchronous geometry queries.
pub fn set_parsed_font(font: Arc<fontdue::Font>) {
    with_data(|d| {
        d.font = Some(font);
        d.revision += 1;
    });
}
pub(crate) fn font() -> Option<Arc<fontdue::Font>> {
    with_data(|d| d.font.clone())
}

pub(crate) fn style_context_current(state: &crate::HostState) -> bool {
    with_data(|d| d.revision == state.style_context_revision.get())
}

/// Install session settings on the JS thread before computing styles or geometry. A settings
/// change invalidates caches even when the DOM itself has not changed.
pub(crate) fn sync_style_context(state: &crate::HostState) {
    let (metrics, dark, reduced_motion, contrast, forced_colors, interaction, revision) =
        with_data(|d| {
            (
                d.metrics,
                d.dark,
                d.reduced_motion,
                d.contrast,
                d.forced_colors,
                d.interaction,
                d.revision,
            )
        });
    style::set_viewport_metrics(metrics.0 as f32, metrics.1 as f32, metrics.2);
    style::set_font_unit_resolver(|cs, unit| {
        let metrics = page_measurer()?;
        let family = cs.font_family.as_deref();
        Some(match unit {
            "ch" => metrics.text_width("0", cs.font_size, cs.font_weight, family),
            "ex" => metrics.x_height(cs.font_size, cs.font_weight, family),
            _ => return None,
        })
    });
    style::set_color_scheme_dark(dark);
    style::set_prefers_reduced_motion(reduced_motion);
    style::set_prefers_contrast(contrast);
    style::set_forced_colors(forced_colors);
    style::set_interaction_state(interaction.0, interaction.1);
    style::set_supports_declaration(crate::environment::cssom::supports_declaration);
    style::set_document_base_url(Some(&state.page_url.borrow()));
    if state.style_context_revision.replace(revision) != revision {
        *state.computed_cache.borrow_mut() = None;
        state.previous_class_style.borrow_mut().take();
        state.rects_dom_version.set(u64::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_cancels_sessions_created_after_an_in_flight_navigation() {
        let host = HostContext::default();
        let initial = host.new_execution();
        host.cancel_execution();
        assert!(initial.is_cancelled());
        let next = host.new_execution();
        assert!(!next.is_cancelled(), "normal cancellation permits reload");

        let navigation_host = host.clone();
        let (resume, delayed) = std::sync::mpsc::channel();
        let navigation = std::thread::spawn(move || {
            delayed.recv().unwrap();
            navigation_host.new_execution()
        });
        host.shutdown_execution();
        assert!(next.is_cancelled());
        resume.send(()).unwrap();
        assert!(navigation.join().unwrap().is_cancelled());
        assert!(
            host.new_execution().is_cancelled(),
            "shutdown stays permanent"
        );
    }
}
