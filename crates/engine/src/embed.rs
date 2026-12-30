//! Headless embedder helpers for hosting Untitled Browser inside external shells (such as an RDP
//! browser server) without depending on the desktop GUI crate.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use flate2::write::ZlibEncoder;
use flate2::Compression;

pub use {dom, js, net, paint, style, wurl};

use crate::{Engine, LoadState};

/// Semantic cursor hint reported for a viewport device-pixel coordinate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorHint {
    Default,
    Pointer,
    Text,
}

/// Request emitted when the user clicks an `<input type="file">` element.
#[derive(Clone, Debug)]
pub struct FileChooserRequest {
    pub node_id: usize,
    pub multiple: bool,
    pub directory: bool,
    pub accept: Vec<String>,
}

pub type FileChooserHandler = Arc<dyn Fn(FileChooserRequest) + Send + Sync>;

/// Classified field inside a detected login/credential form.
#[derive(Clone, Debug)]
pub struct CredFieldInfo {
    pub node_id: usize,
    pub field_id: String,
    pub kind: &'static str,
    pub name: String,
    pub autocomplete: String,
}

/// Trusted Rust-native credential form snapshot for the currently focused field (outside page JS).
#[derive(Clone, Debug)]
pub struct CredFormInfo {
    pub form_id: String,
    pub origin: String,
    pub not_secure: bool,
    pub focused_field_id: String,
    pub fields: Vec<CredFieldInfo>,
    /// Focused input rectangle `(x, y, width, height)` in viewport device pixels.
    pub anchor: (i32, i32, u32, u32),
}

fn guess_mime_from_path(path: &std::path::Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("txt" | "log" | "md") => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("csv") => "text/csv",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn classify_cred_input(el: &dom::ElementData) -> Option<&'static str> {
    if !el.tag.eq_ignore_ascii_case("input") || el.attrs.contains_key("disabled") {
        return None;
    }
    let ty = el
        .attrs
        .get("type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_string());
    let ac = el
        .attrs
        .get("autocomplete")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let name = el
        .attrs
        .get("name")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ty == "password" {
        if ac.contains("new-password") {
            return Some("new-password");
        }
        return Some("password");
    }
    if ac.contains("one-time-code") || name.contains("otp") || name.contains("totp") {
        return Some("totp");
    }
    if ty == "email" || ac.contains("email") || name.contains("email") {
        return Some("email");
    }
    if matches!(ty.as_str(), "text" | "tel" | "username") {
        if ac.contains("username")
            || name.contains("user")
            || name.contains("login")
            || name.contains("account")
        {
            return Some("username");
        }
        return Some("username");
    }
    None
}

impl Engine {
    pub fn set_dialog_handler(&self, handler: Option<js::DialogHandler>) {
        self.js_context.set_dialog_handler(handler);
    }

    pub fn set_permission_handler(&self, handler: Option<js::PermissionHandler>) {
        self.js_context.set_permission_handler(handler);
    }

    pub fn set_geolocation(&self, fix: Option<js::GeolocationFix>) {
        self.js_context.set_geolocation(fix);
    }

    pub fn set_clipboard_bridge(&self, bridge: Option<Arc<dyn js::ClipboardBridge>>) {
        self.js_context.set_clipboard_bridge(bridge);
    }

    pub fn set_fullscreen_handler(&self, handler: Option<js::FullscreenHandler>) {
        self.js_context.set_fullscreen_handler(handler);
    }

    pub fn set_print_handler(&self, handler: Option<js::PrintHandler>) {
        self.js_context.set_print_handler(handler);
    }

    pub fn set_page_bridge_handler(&self, handler: Option<js::PageBridgeHandler>) {
        self.js_context.set_page_bridge_handler(handler);
    }

    pub fn set_cred_save_handler(&self, handler: Option<js::CredSaveHandler>) {
        self.js_context.set_cred_save_handler(handler);
    }

    pub fn set_media_device_bridge(&self, bridge: Option<Arc<dyn js::MediaDeviceBridge>>) {
        self.js_context.set_media_device_bridge(bridge);
    }

    pub fn set_webauthn_bridge(&self, bridge: Option<Arc<dyn js::WebAuthnBridge>>) {
        self.js_context.set_webauthn_bridge(bridge);
    }

    pub fn set_file_chooser_handler(&mut self, handler: Option<FileChooserHandler>) {
        self.file_chooser_handler = handler;
    }

    pub fn set_languages(&self, languages: Vec<String>) {
        self.js_context.set_languages(languages);
    }

    pub fn set_timezone(&self, timezone: Option<String>) {
        self.js_context.set_timezone(timezone);
    }

    pub fn set_idle_state(&self, user_active: bool, screen_unlocked: bool) {
        self.js_context.set_idle_state(user_active, screen_unlocked);
    }

    /// Updates `@media (prefers-reduced-motion)`, `@media (prefers-contrast)`, and
    /// `@media (forced-colors)` for both CSS cascade and JS `matchMedia`.
    pub fn set_media_preferences(
        &mut self,
        reduced_motion: bool,
        contrast: style::ContrastPreference,
        forced_colors: bool,
    ) {
        let _host = self.js_context.enter();
        if self.reduced_motion == reduced_motion
            && self.contrast == contrast
            && self.forced_colors == forced_colors
        {
            return;
        }
        self.reduced_motion = reduced_motion;
        self.contrast = contrast;
        self.forced_colors = forced_colors;
        js::set_prefers_reduced_motion(reduced_motion);
        js::set_prefers_contrast(contrast);
        js::set_forced_colors(forced_colors);
        style::set_prefers_reduced_motion(reduced_motion);
        style::set_prefers_contrast(contrast);
        style::set_forced_colors(forced_colors);
        self.layout_cache = None;
        if let Some(session) = &self.session {
            let (mut snapshot, console) = session.notify_color_scheme_changed();
            snapshot.prune_invalid();
            if let LoadState::Loaded {
                doc, console: c, ..
            } = &mut self.state
            {
                *doc = Some(snapshot);
                c.extend(console);
            }
        }
    }

    /// Like `load_page_with_body`, but also fetches the document's `<link rel="icon">` favicon so
    /// embedders with client-drawn tab strips receive site icons.
    pub fn load_page_with_icon(
        &mut self,
        url: &str,
        body: Option<&str>,
        mut preview: impl FnMut(crate::Framebuffer),
    ) -> i32 {
        self.prepare_navigation();
        self.load_url_inner(url, true, Some(&mut preview), None, body)
    }

    /// Returns `true` if the most recent `load_url`/`load_page` handed off its response to the
    /// registered download handler instead of replacing the current document.
    pub fn last_navigation_was_download(&self) -> bool {
        self.last_navigation_was_download
    }

    /// Fires `beforeunload` on the current page. Returns `true` when navigation may proceed.
    pub fn fire_beforeunload(&self, is_reload: bool) -> bool {
        let _host = self.js_context.enter();
        match &self.session {
            Some(session) => session.fire_beforeunload(is_reload),
            None => true,
        }
    }

    /// Exits document fullscreen if active.
    pub fn exit_fullscreen(&mut self) -> bool {
        let _host = self.js_context.enter();
        let Some(session) = &self.session else {
            return false;
        };
        let (mut snapshot, console) = session.exit_fullscreen();
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
            return true;
        }
        false
    }

    /// Dispatches a Web Notification event (`"click"`, `"close"`, `"show"`) to the page.
    pub fn dispatch_notification_event(&mut self, id: u64, kind: &str) -> bool {
        let _host = self.js_context.enter();
        let Some(session) = &self.session else {
            return false;
        };
        let (mut snapshot, console) = session.dispatch_notification_event(id, kind);
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
            return true;
        }
        false
    }

    /// Dispatches a Media Session action (`"play"`, `"pause"`, `"seekbackward"`, `"seekforward"`,
    /// `"previoustrack"`, `"nexttrack"`, `"stop"`) to the page.
    pub fn dispatch_media_action(&mut self, action: &str) -> bool {
        let _host = self.js_context.enter();
        let Some(session) = &self.session else {
            return false;
        };
        let (mut snapshot, console) = session.dispatch_media_action(action);
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
            return true;
        }
        false
    }

    pub(crate) fn file_input_for_node(&self, node: dom::NodeId) -> Option<FileChooserRequest> {
        let LoadState::Loaded { doc: Some(doc), .. } = &self.state else {
            return None;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if id.0 >= doc.len() {
                break;
            }
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if el.tag.eq_ignore_ascii_case("input")
                    && !el.attrs.contains_key("disabled")
                    && el
                        .attrs
                        .get("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("file"))
                {
                    let accept = el
                        .attrs
                        .get("accept")
                        .map(|s| {
                            s.split(',')
                                .map(|p| p.trim().to_string())
                                .filter(|p| !p.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    return Some(FileChooserRequest {
                        node_id: id.0,
                        multiple: el.attrs.contains_key("multiple"),
                        directory: el.attrs.contains_key("webkitdirectory"),
                        accept,
                    });
                }
            }
            cur = doc.get(id).parent;
        }
        None
    }

    /// Populates `<input type="file">` (`node_id`) with files read from `paths`, or leaves it
    /// unchanged when `paths` is `None` (cancelled).
    pub fn complete_file_chooser(&mut self, node_id: usize, paths: Option<&[PathBuf]>) -> bool {
        const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
        let _host = self.js_context.enter();
        let Some(paths) = paths else {
            return false;
        };
        let Some(session) = &self.session else {
            return false;
        };
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let mime = guess_mime_from_path(path);
            files.push((name, mime, bytes));
        }
        let (changed, mut snapshot, console) = session.set_input_files(node_id, files);
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
        }
        changed
    }

    /// Returns `(resolved_href, suggested_name)` when `(x, y)` hits an `<a href download>` link.
    pub fn download_link_at(&self, x: f32, y: f32) -> Option<(String, Option<String>)> {
        let node = self.mouse_target(x, y)?;
        let LoadState::Loaded {
            doc: Some(doc),
            url: page_url,
            ..
        } = &self.state
        else {
            return None;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if el.tag.eq_ignore_ascii_case("a") && el.attrs.contains_key("download") {
                    if let Some(href) = el.attrs.get("href").filter(|h| !h.trim().is_empty()) {
                        let resolved = crate::resources::resolve_url(page_url, href)?;
                        let suggested = el
                            .attrs
                            .get("download")
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        return Some((resolved, suggested));
                    }
                }
            }
            cur = doc.get(id).parent;
        }
        None
    }

    /// Returns the nearest non-empty `title` attribute under viewport device-pixel `(x, y)`.
    pub fn tooltip_at(&self, x: f32, y: f32) -> Option<String> {
        let node = self.mouse_target(x, y)?;
        let LoadState::Loaded { doc: Some(doc), .. } = &self.state else {
            return None;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if let Some(title) = el.attrs.get("title").map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    return Some(title.to_string());
                }
            }
            cur = doc.get(id).parent;
        }
        None
    }

    /// Returns the DOM node id of the currently focused control, if any.
    pub fn focused_node_id(&self) -> Option<usize> {
        self.focused_node.map(|n| n.0).or_else(|| self.js_context.focus_id())
    }

    fn node_viewport_rect(&self, node_id: usize) -> Option<(i32, i32, u32, u32)> {
        let cache = self.layout_cache.as_ref()?;
        let mut rects: HashMap<usize, layout::Rect> = HashMap::new();
        crate::traversal::collect_node_rects(&cache.root, &self.state, &cache.styles, &mut rects);
        let r = rects.get(&node_id)?;
        Some((
            (r.x - self.scroll_x).round() as i32,
            (r.y - self.scroll_y).round() as i32,
            r.width.max(1.0).round() as u32,
            r.height.max(1.0).round() as u32,
        ))
    }

    /// Returns the viewport device-pixel bounding rectangle `(x, y, width, height)` of the focused
    /// editable text input, if any.
    pub fn focused_input_rect(&self) -> Option<(i32, i32, u32, u32)> {
        if !self.has_text_focus() {
            return None;
        }
        let id = self.focused_node_id()?;
        self.node_viewport_rect(id)
    }

    /// Trusted Rust-native credential form detection for the currently focused `<input>`.
    /// Returns `Some(CredFormInfo)` only when the focused input sits inside a form (or document)
    /// containing a password input. Completely outside page JavaScript.
    pub fn cred_form_for_focused(&self) -> Option<CredFormInfo> {
        let focused = dom::NodeId(self.focused_node_id()?);
        let LoadState::Loaded {
            doc: Some(doc),
            url,
            ..
        } = &self.state
        else {
            return None;
        };
        if focused.0 >= doc.len() {
            return None;
        }
        let dom::NodeData::Element(focused_el) = &doc.get(focused).data else {
            return None;
        };
        let _focused_kind = classify_cred_input(focused_el)?;

        // Find enclosing <form> if any; otherwise scope to document root.
        let mut form_root = doc.root();
        let mut cur = doc.get(focused).parent;
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if el.tag.eq_ignore_ascii_case("form") {
                    form_root = id;
                    break;
                }
            }
            cur = doc.get(id).parent;
        }

        // Collect all candidate inputs inside `form_root` in document order.
        let mut fields = Vec::new();
        let mut has_password = false;
        let mut stack = vec![form_root];
        while let Some(id) = stack.pop() {
            let node = doc.get(id);
            if let dom::NodeData::Element(el) = &node.data {
                if let Some(kind) = classify_cred_input(el) {
                    if kind == "password" || kind == "new-password" {
                        has_password = true;
                    }
                    fields.push(CredFieldInfo {
                        node_id: id.0,
                        field_id: format!("n{}", id.0),
                        kind,
                        name: el.attrs.get("name").cloned().unwrap_or_default(),
                        autocomplete: el.attrs.get("autocomplete").cloned().unwrap_or_default(),
                    });
                }
            }
            for &child in node.children.iter().rev() {
                if child.0 < doc.len() {
                    stack.push(child);
                }
            }
        }
        if !has_password {
            return None;
        }
        let anchor = self.node_viewport_rect(focused.0).unwrap_or((0, 0, 1, 1));
        let parsed = wurl::Url::parse(url).ok();
        let origin = parsed
            .as_ref()
            .map(wurl::Url::origin)
            .unwrap_or_else(|| url.clone());
        let not_secure = parsed
            .as_ref()
            .is_some_and(|u| u.scheme().eq_ignore_ascii_case("http"));
        Some(CredFormInfo {
            form_id: format!("form-{}", form_root.0),
            origin,
            not_secure,
            focused_field_id: format!("n{}", focused.0),
            fields,
            anchor,
        })
    }

    /// Trusted Rust-native credential autofill: writes `(node_id, value)` into DOM `<input>` nodes
    /// and dispatches `input` + `change` events.
    pub fn fill_credentials(&mut self, pairs: &[(usize, String)]) -> bool {
        let _host = self.js_context.enter();
        let Some(session) = &self.session else {
            return false;
        };
        let (changed, mut snapshot, console) = session.fill_input_values(pairs.to_vec());
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
        }
        changed
    }

    /// Replaces the trailing `remove_chars` characters of the currently focused text input with
    /// `insert_text` and fires `input` (for IME composition preedit and commit).
    pub fn replace_focused_tail(&mut self, remove_chars: usize, insert_text: &str) -> bool {
        let _host = self.js_context.enter();
        let Some(node_id) = self.focused_node_id() else {
            return false;
        };
        let Some(session) = &self.session else {
            return false;
        };
        let (changed, mut snapshot, console) =
            session.replace_input_tail(node_id, remove_chars, insert_text);
        snapshot.prune_invalid();
        if let LoadState::Loaded {
            doc, console: c, ..
        } = &mut self.state
        {
            *doc = Some(snapshot);
            c.extend(console);
            self.layout_cache = None;
        }
        changed
    }

    /// Returns a semantic cursor shape for viewport device-pixel `(x, y)` based on the hit DOM node.
    pub fn cursor_at(&self, x: f32, y: f32) -> CursorHint {
        if self.link_at(x, y).is_some() {
            return CursorHint::Pointer;
        }
        let Some(node) = self.mouse_target(x, y) else {
            return CursorHint::Default;
        };
        let LoadState::Loaded { doc: Some(doc), .. } = &self.state else {
            return CursorHint::Default;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                match el.tag.as_str() {
                    "button" | "select" | "summary" | "label" => return CursorHint::Pointer,
                    "textarea" => return CursorHint::Text,
                    "input" => {
                        let ty = el.attrs.get("type").map(|s| s.to_ascii_lowercase());
                        return match ty.as_deref() {
                            Some("button" | "submit" | "reset" | "checkbox" | "radio" | "file" | "range" | "color") => {
                                CursorHint::Pointer
                            }
                            _ => CursorHint::Text,
                        };
                    }
                    _ => {
                        if el
                            .attrs
                            .get("contenteditable")
                            .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                        {
                            return CursorHint::Text;
                        }
                    }
                }
            }
            cur = doc.get(id).parent;
        }
        CursorHint::Default
    }

    /// Returns the resolved image URL if viewport device-pixel `(x, y)` hits an `<img>` element.
    pub fn image_at(&self, x: f32, y: f32) -> Option<String> {
        let node = self.mouse_target(x, y)?;
        let LoadState::Loaded {
            doc: Some(doc),
            url: page_url,
            ..
        } = &self.state
        else {
            return None;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if el.tag == "img" {
                    if let Some(src) = el.attrs.get("src").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        return crate::resources::resolve_url(page_url, src);
                    }
                }
            }
            cur = doc.get(id).parent;
        }
        None
    }

    /// Returns whether viewport device-pixel `(x, y)` hits an editable text input or contenteditable element.
    pub fn is_editable_at(&self, x: f32, y: f32) -> bool {
        self.cursor_at(x, y) == CursorHint::Text
    }
}

/// Encodes one or more straight-alpha RGBA8 page rasters into a valid PDF 1.5 document using
/// Flate-compressed RGB image streams (alpha composited onto white).
pub fn write_rgba_pages_pdf(
    pages: &[(u32, u32, &[u8])],
    title: &str,
    out: &mut impl Write,
) -> io::Result<()> {
    struct Counter<W> {
        inner: W,
        written: usize,
    }
    impl<W: Write> Write for Counter<W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.inner.write(buf)?;
            self.written += n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    let mut w = Counter {
        inner: out,
        written: 0,
    };
    w.write_all(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n")?;

    let mut offsets: Vec<usize> = vec![0]; // object 0 (free)
    let page_count = pages.len();
    let catalog_id = 1usize;
    let pages_id = 2usize;
    let info_id = 3usize;
    let first_page_id = 4usize;

    let mut page_ids = Vec::with_capacity(page_count);
    for i in 0..page_count {
        page_ids.push(first_page_id + i * 3);
    }

    // 1: Catalog
    offsets.push(w.written);
    write!(
        w,
        "{catalog_id} 0 obj\n<< /Type /Catalog /Pages {pages_id} 0 R >>\nendobj\n"
    )?;

    // 2: Pages
    offsets.push(w.written);
    write!(w, "{pages_id} 0 obj\n<< /Type /Pages /Kids [")?;
    for id in &page_ids {
        write!(w, " {id} 0 R")?;
    }
    write!(w, " ] /Count {page_count} >>\nendobj\n")?;

    // 3: Info
    let escaped_title = title
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    offsets.push(w.written);
    write!(
        w,
        "{info_id} 0 obj\n<< /Title ({escaped_title}) /Producer (Untitled Browser) >>\nendobj\n"
    )?;

    for (i, &(pw, ph, rgba)) in pages.iter().enumerate() {
        let page_id = first_page_id + i * 3;
        let content_id = page_id + 1;
        let image_id = page_id + 2;

        let width_pt = (pw.max(1) as f64) * 72.0 / 96.0;
        let height_pt = (ph.max(1) as f64) * 72.0 / 96.0;

        let mut rgb = Vec::with_capacity((pw as usize) * (ph as usize) * 3);
        for px in rgba.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let inv = 255 - a;
            rgb.push(((u16::from(px[0]) * a + 255 * inv) / 255) as u8);
            rgb.push(((u16::from(px[1]) * a + 255 * inv) / 255) as u8);
            rgb.push(((u16::from(px[2]) * a + 255 * inv) / 255) as u8);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&rgb)?;
        let compressed = encoder.finish()?;

        // Page object
        offsets.push(w.written);
        write!(
            w,
            "{page_id} 0 obj\n<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {width_pt:.2} {height_pt:.2}] \
             /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        )?;

        // Content stream
        let content = format!("q {width_pt:.2} 0 0 {height_pt:.2} 0 0 cm /Im0 Do Q\n");
        offsets.push(w.written);
        write!(
            w,
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
            content.len()
        )?;

        // Image XObject
        offsets.push(w.written);
        write!(
            w,
            "{image_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {pw} /Height {ph} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )?;
        w.write_all(&compressed)?;
        w.write_all(b"\nendstream\nendobj\n")?;
    }

    let xref_offset = w.written;
    write!(w, "xref\n0 {}\n0000000000 65535 f \n", offsets.len())?;
    for offset in offsets.iter().skip(1) {
        writeln!(w, "{offset:010} 00000 n ")?;
    }
    write!(
        w,
        "trailer\n<< /Size {} /Root {catalog_id} 0 R /Info {info_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        offsets.len()
    )?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_pdf_header_and_trailer() {
        let rgba = vec![255u8; 4 * 4 * 4];
        let mut pdf = Vec::new();
        write_rgba_pages_pdf(&[(4, 4, &rgba)], "Test (Page)", &mut pdf).expect("pdf write");
        assert!(pdf.starts_with(b"%PDF-1.5\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Title (Test \\(Page\\))"));
    }

    #[test]
    fn proxy_and_accept_language_overrides_roundtrip() {
        net::set_accept_language(Some("fr-CA,fr;q=0.9".into()));
        net::set_accept_language(None);
        net::set_proxy(
            Some("http=proxy-a:3128;https=proxy-b:8443".into()),
            Some("localhost;*.internal.example".into()),
        );
        net::set_proxy(None, None);
    }

    #[test]
    fn embedder_web_apis_and_trusted_credentials_end_to_end() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Mutex;

        let mut engine = Engine::new();
        engine.set_viewport(800, 600, 1.0);

        // Dialog handler
        let dialogs = Arc::new(Mutex::new(Vec::<String>::new()));
        let dialogs_cb = Arc::clone(&dialogs);
        engine.set_dialog_handler(Some(Arc::new(move |kind| match kind {
            js::DialogKind::Alert(m) => {
                dialogs_cb.lock().unwrap().push(format!("alert:{m}"));
                js::DialogAnswer { accept: true, text: String::new() }
            }
            js::DialogKind::Confirm(m) => {
                dialogs_cb.lock().unwrap().push(format!("confirm:{m}"));
                js::DialogAnswer { accept: true, text: String::new() }
            }
            js::DialogKind::Prompt { message, default_value } => {
                dialogs_cb.lock().unwrap().push(format!("prompt:{message}:{default_value}"));
                js::DialogAnswer { accept: true, text: "hello-user".to_string() }
            }
            js::DialogKind::BeforeUnload { is_reload } => {
                dialogs_cb.lock().unwrap().push(format!("beforeunload:{is_reload}"));
                js::DialogAnswer { accept: false, text: String::new() }
            }
        })));

        // Permissions + Geolocation
        engine.set_permission_handler(Some(Arc::new(|kind, _origin, _prompt| match kind {
            js::PermissionKind::Geolocation | js::PermissionKind::Notifications => {
                js::PermissionStatus::Granted
            }
            _ => js::PermissionStatus::Prompt,
        })));
        engine.set_geolocation(Some(js::GeolocationFix {
            latitude: 45.5017,
            longitude: -73.5673,
            accuracy: 10.0,
            altitude: None,
            altitude_accuracy: None,
            heading: None,
            speed: None,
            timestamp_ms: 1700000000000.0,
        }));

        // Process-private clipboard
        struct TestClipboard(Mutex<String>);
        impl js::ClipboardBridge for TestClipboard {
            fn read_text(&self) -> Option<String> {
                Some(self.0.lock().unwrap().clone())
            }
            fn write_text(&self, text: &str) {
                *self.0.lock().unwrap() = text.to_string();
            }
        }
        let clip = Arc::new(TestClipboard(Mutex::new(String::new())));
        engine.set_clipboard_bridge(Some(clip));

        // Fullscreen + Print + PageBridge + CredSave
        let fs_events = Arc::new(Mutex::new(Vec::<bool>::new()));
        let fs_cb = Arc::clone(&fs_events);
        engine.set_fullscreen_handler(Some(Arc::new(move |entered| {
            fs_cb.lock().unwrap().push(entered);
        })));
        let printed = Arc::new(AtomicBool::new(false));
        let printed_cb = Arc::clone(&printed);
        engine.set_print_handler(Some(Arc::new(move || {
            printed_cb.store(true, Ordering::SeqCst);
        })));
        let bridge_msgs = Arc::new(Mutex::new(Vec::<String>::new()));
        let bridge_cb = Arc::clone(&bridge_msgs);
        engine.set_page_bridge_handler(Some(Arc::new(move |json| {
            bridge_cb.lock().unwrap().push(json);
        })));
        let saved_creds = Arc::new(Mutex::new(Vec::<js::CredSaveEvent>::new()));
        let saved_cb = Arc::clone(&saved_creds);
        engine.set_cred_save_handler(Some(Arc::new(move |ev| {
            saved_cb.lock().unwrap().push(ev);
        })));

        // Languages, timezone, idle state, media preferences
        engine.set_languages(vec!["fr-CA".into(), "fr".into()]);
        engine.set_timezone(Some("America/Toronto".into()));
        engine.set_idle_state(false, false);
        engine.set_media_preferences(true, style::ContrastPreference::More, true);

        let html = r#"<!doctype html><html><body>
            <form id="login" action="/login" method="post">
                <input id="u" name="username" type="text" title="Enter username">
                <input id="p" name="password" type="password">
                <input id="f" type="file">
            </form>
            <script>
                window.__res = {};
                alert('hi');
                window.__res.c = confirm('sure?');
                window.__res.p = prompt('name?', 'def');
                window.print();
                window.__res.lang = navigator.language;
                window.__res.rm = matchMedia('(prefers-reduced-motion: reduce)').matches;
                window.__res.pc = matchMedia('(prefers-contrast: more)').matches;
                window.__res.fc = matchMedia('(forced-colors: active)').matches;
                var idle = new IdleDetector();
                window.__res.idle = idle.userState + ':' + idle.screenState;
                navigator.geolocation.getCurrentPosition(function(pos) {
                    window.__res.lat = pos.coords.latitude;
                });
                navigator.clipboard.writeText('clip-ok').then(function() {
                    return navigator.clipboard.readText();
                }).then(function(t) { window.__res.clip = t; });
                document.body.requestFullscreen();
                window.__res.fsIn = (document.fullscreenElement === document.body);
                var n = new Notification('Build Ready', { body: 'All green', tag: 'ci' });
                n.onclick = function() { window.__res.notifClicked = true; };
                navigator.mediaSession.metadata = new MediaMetadata({ title: 'Track 1', artist: 'Band' });
                navigator.mediaSession.playbackState = 'playing';
                navigator.mediaSession.setActionHandler('pause', function() { window.__res.paused = true; });
                window.addEventListener('beforeunload', function(e) { e.preventDefault(); });
            </script>
        </body></html>"#;

        let mut path = std::env::temp_dir();
        path.push(format!("untitled_embed_test_{}.html", std::process::id()));
        std::fs::write(&path, html).unwrap();
        let url = format!("file://{}", path.display());
        assert_eq!(engine.load_url(&url), 0);
        let _ = engine.render();
        let _ = engine.tick();

        let eval = |eng: &mut Engine, code: &str| eng.console_eval(code);
        assert_eq!(eval(&mut engine, "String(window.__res.c)"), "true");
        assert_eq!(eval(&mut engine, "window.__res.p"), "hello-user");
        assert_eq!(eval(&mut engine, "window.__res.lang"), "fr-CA");
        assert_eq!(eval(&mut engine, "String(window.__res.rm)"), "true");
        assert_eq!(eval(&mut engine, "String(window.__res.pc)"), "true");
        assert_eq!(eval(&mut engine, "String(window.__res.fc)"), "true");
        assert_eq!(eval(&mut engine, "window.__res.idle"), "idle:locked");
        assert_eq!(eval(&mut engine, "String(window.__res.lat)"), "45.5017");
        assert_eq!(eval(&mut engine, "window.__res.clip"), "clip-ok");
        assert_eq!(eval(&mut engine, "String(window.__res.fsIn)"), "true");
        assert!(printed.load(Ordering::SeqCst));
        assert_eq!(*fs_events.lock().unwrap(), vec![true]);

        // Exit fullscreen + Notification click + Media Session pause + beforeunload
        assert!(engine.exit_fullscreen());
        assert_eq!(*fs_events.lock().unwrap(), vec![true, false]);
        assert!(engine.dispatch_media_action("pause"));
        assert_eq!(eval(&mut engine, "String(window.__res.paused)"), "true");
        assert!(!engine.fire_beforeunload(false));

        let msgs = bridge_msgs.lock().unwrap().clone();
        assert!(msgs.iter().any(|m| m.contains("\"type\":\"notifShow\"") && m.contains("Build Ready")));
        assert!(msgs.iter().any(|m| m.contains("\"type\":\"mediaSession\"") && m.contains("Track 1")));

        // Trusted credential detection + fill + save (outside page JS)
        let u_id: usize = eval(&mut engine, "document.getElementById('u').__node")
            .parse()
            .expect("u node id");
        let p_id: usize = eval(&mut engine, "document.getElementById('p').__node")
            .parse()
            .expect("p node id");
        let f_id: usize = eval(&mut engine, "document.getElementById('f').__node")
            .parse()
            .expect("f node id");
        assert!(engine.focus_text_field(u_id));
        let _ = engine.render();
        let cred_form = engine.cred_form_for_focused().expect("detected cred form");
        assert_eq!(cred_form.fields.len(), 2);
        assert!(engine.fill_credentials(&[
            (u_id, "alice".into()),
            (p_id, "hunter2".into()),
        ]));
        assert_eq!(eval(&mut engine, "document.getElementById('u').value"), "alice");
        assert_eq!(eval(&mut engine, "document.getElementById('p').value"), "hunter2");
        let _ = engine.console_eval("document.getElementById('login').requestSubmit()");
        let saves = saved_creds.lock().unwrap();
        assert_eq!(saves.len(), 1);
        assert_eq!(saves[0].username, "alice");
        assert_eq!(saves[0].password, "hunter2");

        // File chooser completion
        let mut sample = std::env::temp_dir();
        sample.push(format!("untitled_upload_{}.txt", std::process::id()));
        std::fs::write(&sample, b"uploaded-data").unwrap();
        assert!(engine.complete_file_chooser(f_id, Some(std::slice::from_ref(&sample))));
        assert_eq!(eval(&mut engine, "String(document.getElementById('f').files.length)"), "1");
        assert_eq!(
            eval(&mut engine, "document.getElementById('f').files[0].name"),
            sample.file_name().unwrap().to_str().unwrap()
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&sample);

        // A page without a beforeunload handler must allow navigation without prompting.
        let mut plain_path = std::env::temp_dir();
        plain_path.push(format!("untitled_plain_{}.html", std::process::id()));
        std::fs::write(&plain_path, "<!doctype html><html><body>Plain</body></html>").unwrap();
        let before_count = dialogs.lock().unwrap().len();
        assert_eq!(engine.load_url(&format!("file://{}", plain_path.display())), 0);
        assert!(engine.fire_beforeunload(false));
        assert_eq!(dialogs.lock().unwrap().len(), before_count);
        let _ = std::fs::remove_file(&plain_path);
    }
}
