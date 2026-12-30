//! Embedder-backed Web APIs for remote browser hosting (dialogs, permissions, geolocation,
//! process-private clipboard, fullscreen, print, notifications, media session, remote media
//! devices, remote WebAuthn, idle state, and timezone override).
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_NOTIF_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_WATCH_ID: AtomicU64 = AtomicU64::new(1);

const FULLSCREEN_EL: &str = "remote.fullscreenElement";
const NOTIF_MAP: &str = "remote.notifications";
const MEDIA_ACTIONS: &str = "remote.mediaActions";
const MEDIA_STATE: &str = "remote.mediaState";
const MEDIA_META: &str = "remote.mediaMetadata";

fn page_origin(ctx: &mut Ctx) -> String {
    let url = host_state(ctx).page_url.borrow().clone();
    wurl::Url::parse(&url)
        .map(|u| u.origin())
        .unwrap_or_else(|_| url)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn emit_bridge(json: String) {
    if let Some(handler) = host_context::page_bridge_handler() {
        handler(json);
    }
}

fn map_permission_name(name: &str) -> Option<PermissionKind> {
    match name {
        "geolocation" => Some(PermissionKind::Geolocation),
        "camera" => Some(PermissionKind::Camera),
        "microphone" => Some(PermissionKind::Microphone),
        "notifications" => Some(PermissionKind::Notifications),
        _ => None,
    }
}

fn check_permission(ctx: &mut Ctx, kind: PermissionKind, prompt: bool) -> PermissionStatus {
    let origin = page_origin(ctx);
    match host_context::permission_handler() {
        Some(handler) => handler(kind, &origin, prompt),
        None => PermissionStatus::Denied,
    }
}

fn status_str(status: PermissionStatus) -> &'static str {
    match status {
        PermissionStatus::Granted => "granted",
        PermissionStatus::Denied => "denied",
        PermissionStatus::Prompt => "prompt",
    }
}

fn notif_permission_str(status: PermissionStatus) -> &'static str {
    match status {
        PermissionStatus::Granted => "granted",
        PermissionStatus::Denied => "denied",
        PermissionStatus::Prompt => "default",
    }
}

// -------------------------------------------------------------------------------------------------
// Window dialogs (alert, confirm, prompt) & print
// -------------------------------------------------------------------------------------------------

fn dialog_op(ctx: &mut Ctx, _: Value, name: &'static str, args: &[Value]) -> Js {
    let _host = enter_host(ctx);
    if name == "print" {
        if let Some(handler) = host_context::print_handler() {
            handler();
        }
        return Ok(Undefined);
    }
    let Some(handler) = host_context::dialog_handler() else {
        return Ok(match name {
            "confirm" => Bool(false),
            "prompt" => Null,
            _ => Undefined,
        });
    };
    let msg = if args.is_empty() || matches!(arg(args, 0), Undefined) {
        String::new()
    } else {
        ctx.coerce_string(arg(args, 0))?.to_string()
    };
    match name {
        "alert" => {
            let _ = handler(DialogKind::Alert(msg));
            Ok(Undefined)
        }
        "confirm" => {
            let ans = handler(DialogKind::Confirm(msg));
            Ok(Bool(ans.accept))
        }
        "prompt" => {
            let default_value = if args.len() < 2 || matches!(arg(args, 1), Undefined) {
                String::new()
            } else {
                ctx.coerce_string(arg(args, 1))?.to_string()
            };
            let ans = handler(DialogKind::Prompt {
                message: msg,
                default_value,
            });
            if ans.accept {
                Ok(Value::str(ans.text))
            } else {
                Ok(Null)
            }
        }
        _ => Ok(Undefined),
    }
}

pub(crate) fn fire_beforeunload(ctx: &mut Ctx, is_reload: bool) -> Js<bool> {
    let _host = enter_host(ctx);
    let ev = event(
        ctx,
        "Event",
        "beforeunload",
        &[("bubbles", Bool(false)), ("cancelable", Bool(true))],
    )?;
    ctx.member_set(&ev, "returnValue", Value::str(""))?;
    let g = ctx.global_this();
    let mut needs_prompt = false;
    if let Ok(handler) = ctx.member_get(&g, "onbeforeunload") {
        if handler.is_callable() {
            if let Ok(ret) = ctx.invoke(handler, g.clone(), std::slice::from_ref(&ev)) {
                if !matches!(ret, Undefined | Null) {
                    needs_prompt = true;
                }
            }
        }
    }
    let not_prevented = invoke(ctx, &g, "dispatchEvent", std::slice::from_ref(&ev))?
        .boolean_value(ctx);
    if !not_prevented {
        needs_prompt = true;
    }
    if let Ok(rv) = ctx.member_get(&ev, "returnValue") {
        if !matches!(rv, Undefined | Null | Bool(false)) {
            if let Ok(s) = ctx.coerce_string(&rv) {
                if !s.is_empty() {
                    needs_prompt = true;
                }
            }
        }
    }
    if !needs_prompt {
        return Ok(true);
    }
    match host_context::dialog_handler() {
        Some(handler) => Ok(handler(DialogKind::BeforeUnload { is_reload }).accept),
        None => Ok(true),
    }
}

// -------------------------------------------------------------------------------------------------
// Process-private Clipboard (navigator.clipboard.readText / writeText)
// -------------------------------------------------------------------------------------------------

fn install_clipboard_api(ctx: &mut Ctx, nav: &Value) -> Js<()> {
    let clip = ctx.member_get(nav, "clipboard")?;
    if clip.as_obj().is_none() {
        return Ok(());
    }
    let read_text = ctx.new_native_fn(
        "readText",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let Some(bridge) = host_context::clipboard_bridge() else {
                let err = exception(ctx, "NotAllowedError", "Clipboard access is unavailable.");
                return promise(ctx, Err(err));
            };
            let text = bridge.read_text().unwrap_or_default();
            promise(ctx, Ok(Value::str(text)))
        }),
    );
    let write_text = ctx.new_native_fn(
        "writeText",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let Some(bridge) = host_context::clipboard_bridge() else {
                let err = exception(ctx, "NotAllowedError", "Clipboard access is unavailable.");
                return promise(ctx, Err(err));
            };
            let text = ctx.coerce_string(arg(args, 0))?;
            bridge.write_text(&text);
            promise(ctx, Ok(Undefined))
        }),
    );
    ctx.member_set(&clip, "readText", read_text)?;
    ctx.member_set(&clip, "writeText", write_text)?;
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// Permissions API (navigator.permissions.query)
// -------------------------------------------------------------------------------------------------

fn install_permissions_api(ctx: &mut Ctx, nav: &Value) -> Js<()> {
    let perms = Value::Obj(ctx.new_object());
    let query = ctx.new_native_fn(
        "query",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let desc = arg(args, 0);
            if desc.as_obj().is_none() {
                let err = ctx.make_error("TypeError", "Expected a PermissionDescriptor object");
                return promise(ctx, Err(err));
            }
            let raw_name = ctx.member_get(desc, "name")?;
            let name = ctx.coerce_string(&raw_name)?;
            let Some(kind) = map_permission_name(&name) else {
                let err = ctx.make_error(
                    "TypeError",
                    format!("Unsupported permission name: {name}"),
                );
                return promise(ctx, Err(err));
            };
            let state = status_str(check_permission(ctx, kind, false));
            let obj = object(
                ctx,
                &[
                    ("name", Value::str(&*name)),
                    ("state", Value::str(state)),
                    ("onchange", Null),
                ],
            )?;
            noop(ctx, &obj, "addEventListener removeEventListener")?;
            promise(ctx, Ok(obj))
        }),
    );
    ctx.member_set(&perms, "query", query)?;
    ctx.member_set(nav, "permissions", perms)
}

// -------------------------------------------------------------------------------------------------
// Geolocation API (navigator.geolocation)
// -------------------------------------------------------------------------------------------------

fn make_geo_error(ctx: &mut Ctx, code: u32, message: &str) -> Js {
    object(
        ctx,
        &[
            ("code", Num(f64::from(code))),
            ("message", Value::str(message)),
            ("PERMISSION_DENIED", Num(1.)),
            ("POSITION_UNAVAILABLE", Num(2.)),
            ("TIMEOUT", Num(3.)),
        ],
    )
}

fn deliver_geolocation(ctx: &mut Ctx, ok_cb: &Value, err_cb: &Value) -> Js<()> {
    let status = check_permission(ctx, PermissionKind::Geolocation, true);
    if status != PermissionStatus::Granted {
        if err_cb.is_callable() {
            let err = make_geo_error(ctx, 1, "User denied Geolocation")?;
            let _ = ctx.invoke(err_cb.clone(), Undefined, &[err]);
        }
        return Ok(());
    }
    let Some(fix) = host_context::geolocation_fix() else {
        if err_cb.is_callable() {
            let err = make_geo_error(ctx, 2, "Geolocation position unavailable")?;
            let _ = ctx.invoke(err_cb.clone(), Undefined, &[err]);
        }
        return Ok(());
    };
    let opt_num = |v: Option<f64>| v.map_or(Null, Num);
    let coords = object(
        ctx,
        &[
            ("latitude", Num(fix.latitude)),
            ("longitude", Num(fix.longitude)),
            ("accuracy", Num(fix.accuracy)),
            ("altitude", opt_num(fix.altitude)),
            ("altitudeAccuracy", opt_num(fix.altitude_accuracy)),
            ("heading", opt_num(fix.heading)),
            ("speed", opt_num(fix.speed)),
        ],
    )?;
    let pos = object(
        ctx,
        &[("coords", coords), ("timestamp", Num(fix.timestamp_ms))],
    )?;
    if ok_cb.is_callable() {
        let _ = ctx.invoke(ok_cb.clone(), Undefined, &[pos]);
    }
    Ok(())
}

fn install_geolocation_api(ctx: &mut Ctx, nav: &Value) -> Js<()> {
    let geo = ctx.member_get(nav, "geolocation")?;
    if geo.as_obj().is_none() {
        return Ok(());
    }
    let get_cur = ctx.new_native_fn(
        "getCurrentPosition",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let ok_cb = arg(args, 0);
            if !ok_cb.is_callable() {
                return Err(ctx.make_error("TypeError", "Expected a success callback"));
            }
            let err_cb = arg(args, 1);
            deliver_geolocation(ctx, ok_cb, err_cb)?;
            Ok(Undefined)
        }),
    );
    let watch = ctx.new_native_fn(
        "watchPosition",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let ok_cb = arg(args, 0);
            if !ok_cb.is_callable() {
                return Err(ctx.make_error("TypeError", "Expected a success callback"));
            }
            let err_cb = arg(args, 1);
            let id = NEXT_WATCH_ID.fetch_add(1, Ordering::Relaxed);
            deliver_geolocation(ctx, ok_cb, err_cb)?;
            Ok(Num(id as f64))
        }),
    );
    let clear = ctx.new_native_fn("clearWatch", 1, Rc::new(|_, _, _| Ok(Undefined)));
    ctx.member_set(&geo, "getCurrentPosition", get_cur)?;
    ctx.member_set(&geo, "watchPosition", watch)?;
    ctx.member_set(&geo, "clearWatch", clear)
}

// -------------------------------------------------------------------------------------------------
// Fullscreen API (Element.requestFullscreen, document.exitFullscreen, fullscreenElement)
// -------------------------------------------------------------------------------------------------

fn set_fullscreen_element(ctx: &mut Ctx, el: Value) -> Js<()> {
    let g = ctx.global_this();
    let entered = !matches!(el, Null | Undefined);
    ctx.set_realm_value_for_host(&g, FULLSCREEN_EL, el.clone());
    if let Some(handler) = host_context::fullscreen_handler() {
        handler(entered);
    }
    let doc = global(ctx, "document")?;
    let ev = event(
        ctx,
        "Event",
        "fullscreenchange",
        &[("bubbles", Bool(true)), ("cancelable", Bool(false))],
    )?;
    if entered && el.as_obj().is_some() {
        let _ = invoke(ctx, &el, "dispatchEvent", std::slice::from_ref(&ev));
    } else if doc.as_obj().is_some() {
        let _ = invoke(ctx, &doc, "dispatchEvent", std::slice::from_ref(&ev));
    }
    Ok(())
}

pub(crate) fn exit_fullscreen(ctx: &mut Ctx) -> Js {
    let _host = enter_host(ctx);
    let g = ctx.global_this();
    let current = ctx
        .realm_value_for_host(&g, FULLSCREEN_EL)
        .unwrap_or(Null);
    if !matches!(current, Null | Undefined) {
        set_fullscreen_element(ctx, Null)?;
    }
    Ok(Undefined)
}

fn install_fullscreen_api(ctx: &mut Ctx) -> Js<()> {
    let g = ctx.global_this();
    ctx.set_realm_value_for_host(&g, FULLSCREEN_EL, Null);
    let el_proto = prototype(ctx, "Element")?;
    let req_fs = ctx.new_native_fn(
        "requestFullscreen",
        0,
        Rc::new(|ctx, this, _| {
            let _host = enter_host(ctx);
            set_fullscreen_element(ctx, this)?;
            promise(ctx, Ok(Undefined))
        }),
    );
    hidden(ctx, &el_proto, "requestFullscreen", req_fs)?;

    let doc = global(ctx, "document")?;
    if doc.as_obj().is_some() {
        let get_el = ctx.new_native_fn(
            "get fullscreenElement",
            0,
            Rc::new(|ctx, _, _| {
                Ok(ctx
                    .realm_value_for_host(&ctx.global_this(), FULLSCREEN_EL)
                    .unwrap_or(Null))
            }),
        );
        ctx.define_accessor_value(&doc, "fullscreenElement", Some(get_el), None, true);
        let get_enabled = ctx.new_native_fn(
            "get fullscreenEnabled",
            0,
            Rc::new(|_, _, _| Ok(Bool(true))),
        );
        ctx.define_accessor_value(&doc, "fullscreenEnabled", Some(get_enabled), None, true);
        let exit_fs = ctx.new_native_fn(
            "exitFullscreen",
            0,
            Rc::new(|ctx, _, _| {
                exit_fullscreen(ctx)?;
                promise(ctx, Ok(Undefined))
            }),
        );
        ctx.member_set(&doc, "exitFullscreen", exit_fs)?;
    }
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// Web Notifications API (window.Notification, NOW-BROWSER 0x27)
// -------------------------------------------------------------------------------------------------

fn notif_init(ctx: &mut Ctx, obj: &Value, args: &[Value]) -> Js {
    let _host = enter_host(ctx);
    let title = ctx.coerce_string(arg(args, 0))?.to_string();
    let opts = arg(args, 1);
    let read_opt_str = |ctx: &mut Ctx, key: &str| -> Js<String> {
        if opts.as_obj().is_none() {
            return Ok(String::new());
        }
        let v = ctx.member_get(opts, key)?;
        if matches!(v, Undefined | Null) {
            Ok(String::new())
        } else {
            Ok(ctx.coerce_string(&v)?.to_string())
        }
    };
    let read_opt_bool = |ctx: &mut Ctx, key: &str| -> Js<bool> {
        if opts.as_obj().is_none() {
            return Ok(false);
        }
        flag(ctx, opts, key)
    };
    let body = read_opt_str(ctx, "body")?;
    let tag = read_opt_str(ctx, "tag")?;
    let icon = read_opt_str(ctx, "icon")?;
    let silent = read_opt_bool(ctx, "silent")?;
    let require_interaction = read_opt_bool(ctx, "requireInteraction")?;

    let id = NEXT_NOTIF_ID.fetch_add(1, Ordering::Relaxed);
    hidden(ctx, obj, "__notifId", Num(id as f64))?;
    ctx.member_set(obj, "title", Value::str(&title))?;
    ctx.member_set(obj, "body", Value::str(&body))?;
    ctx.member_set(obj, "tag", Value::str(&tag))?;
    ctx.member_set(obj, "icon", Value::str(&icon))?;
    ctx.member_set(obj, "silent", Bool(silent))?;
    ctx.member_set(obj, "requireInteraction", Bool(require_interaction))?;
    ctx.member_set(obj, "onclick", Null)?;
    ctx.member_set(obj, "onclose", Null)?;
    ctx.member_set(obj, "onshow", Null)?;
    ctx.member_set(obj, "onerror", Null)?;
    events::handlers::init_listeners(ctx, obj)?;

    let status = check_permission(ctx, PermissionKind::Notifications, false);
    if status == PermissionStatus::Granted {
        let map = collections::root(ctx, NOTIF_MAP);
        ctx.member_set(&map, &id.to_string(), obj.clone())?;
        let origin = page_origin(ctx);
        let payload = format!(
            "{{\"type\":\"notifShow\",\"id\":{id},\"title\":{},\"body\":{},\"tag\":{},\"icon\":{},\"silent\":{silent},\"requireInteraction\":{require_interaction},\"origin\":{}}}",
            json_escape(&title),
            json_escape(&body),
            json_escape(&tag),
            json_escape(&icon),
            json_escape(&origin),
        );
        emit_bridge(payload);
    }
    Ok(Undefined)
}

pub(crate) fn dispatch_notification_event(ctx: &mut Ctx, id: u64, kind: &str) -> Js {
    let _host = enter_host(ctx);
    let map = collections::root(ctx, NOTIF_MAP);
    let key = id.to_string();
    let obj = ctx.member_get(&map, &key)?;
    if obj.as_obj().is_none() {
        return Ok(Undefined);
    }
    if kind == "close" {
        ctx.member_set(&map, &key, Undefined)?;
    }
    let prop = match kind {
        "click" => "onclick",
        "close" => "onclose",
        "show" => "onshow",
        _ => "onerror",
    };
    let ev = event(ctx, "Event", kind, &[])?;
    if let Ok(handler) = ctx.member_get(&obj, prop) {
        if handler.is_callable() {
            let _ = ctx.invoke(handler, obj.clone(), std::slice::from_ref(&ev));
        }
    }
    let _ = invoke(ctx, &obj, "dispatchEvent", &[ev]);
    Ok(Undefined)
}

fn install_notification_api(ctx: &mut Ctx, g: &Value) -> Js<()> {
    let map = Value::Obj(ctx.new_object());
    ctx.set_realm_value_for_host(g, NOTIF_MAP, map);
    let ctor = constructor(ctx, "Notification", 1, notif_init)?;
    let get_perm = ctx.new_native_fn(
        "get permission",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let s = notif_permission_str(check_permission(ctx, PermissionKind::Notifications, false));
            Ok(Value::str(s))
        }),
    );
    ctx.define_accessor_value(&ctor, "permission", Some(get_perm), None, true);
    let req_perm = ctx.new_native_fn(
        "requestPermission",
        0,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let status = check_permission(ctx, PermissionKind::Notifications, true);
            let s = Value::str(notif_permission_str(status));
            let cb = arg(args, 0);
            if cb.is_callable() {
                let _ = ctx.invoke(cb.clone(), Undefined, std::slice::from_ref(&s));
            }
            promise(ctx, Ok(s))
        }),
    );
    ctx.member_set(&ctor, "requestPermission", req_perm)?;

    let proto = ctx.member_get(&ctor, "prototype")?;
    let close = ctx.new_native_fn(
        "close",
        0,
        Rc::new(|ctx, this, _| {
            let _host = enter_host(ctx);
            if let Some(id) = ctx.member_get(&this, "__notifId")?.as_num_opt() {
                let id = id as u64;
                let map = collections::root(ctx, NOTIF_MAP);
                ctx.member_set(&map, &id.to_string(), Undefined)?;
                emit_bridge(format!("{{\"type\":\"notifClose\",\"id\":{id}}}"));
            }
            Ok(Undefined)
        }),
    );
    hidden(ctx, &proto, "close", close)?;
    let et_proto = prototype(ctx, "EventTarget")?;
    for name in ["addEventListener", "removeEventListener", "dispatchEvent"] {
        if let Ok(f) = ctx.member_get(&et_proto, name) {
            hidden(ctx, &proto, name, f)?;
        }
    }
    hidden(ctx, g, "Notification", ctor)
}

// -------------------------------------------------------------------------------------------------
// Media Session API (navigator.mediaSession + MediaMetadata, NOW-BROWSER 0x29)
// -------------------------------------------------------------------------------------------------

const MEDIA_ACTION_NAMES: &[&str] = &[
    "play",
    "pause",
    "seekbackward",
    "seekforward",
    "previoustrack",
    "nexttrack",
    "stop",
];

fn emit_media_session(ctx: &mut Ctx) -> Js<()> {
    let g = ctx.global_this();
    let state = ctx
        .realm_value_for_host(&g, MEDIA_STATE)
        .and_then(|v| ctx.coerce_string(&v).ok().map(|s| s.to_string()))
        .unwrap_or_else(|| "none".to_string());
    let meta = ctx.realm_value_for_host(&g, MEDIA_META).unwrap_or(Null);
    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut artwork_url = String::new();
    if meta.as_obj().is_some() {
        for (k, slot) in [
            ("title", &mut title),
            ("artist", &mut artist),
            ("album", &mut album),
        ] {
            if let Ok(v) = ctx.member_get(&meta, k) {
                if !matches!(v, Null | Undefined) {
                    if let Ok(s) = ctx.coerce_string(&v) {
                        *slot = s.to_string();
                    }
                }
            }
        }
        if let Ok(art) = ctx.member_get(&meta, "artwork") {
            if art.as_obj().is_some() {
                if let Ok(first) = ctx.member_get(&art, "0") {
                    if first.as_obj().is_some() {
                        if let Ok(src) = ctx.member_get(&first, "src") {
                            if !matches!(src, Null | Undefined) {
                                if let Ok(s) = ctx.coerce_string(&src) {
                                    artwork_url = s.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let actions_map = collections::root(ctx, MEDIA_ACTIONS);
    let mut actions = Vec::new();
    for &name in MEDIA_ACTION_NAMES {
        if ctx
            .member_get(&actions_map, name)
            .is_ok_and(|v| v.is_callable())
        {
            actions.push(json_escape(name));
        }
    }
    let payload = format!(
        "{{\"type\":\"mediaSession\",\"state\":{},\"title\":{},\"artist\":{},\"album\":{},\"artworkUrl\":{},\"actions\":[{}]}}",
        json_escape(&state),
        json_escape(&title),
        json_escape(&artist),
        json_escape(&album),
        json_escape(&artwork_url),
        actions.join(","),
    );
    emit_bridge(payload);
    Ok(())
}

pub(crate) fn notify_media_playback(ctx: &mut Ctx, playing: bool) {
    let _host = enter_host(ctx);
    let g = ctx.global_this();
    let next = if playing { "playing" } else { "paused" };
    ctx.set_realm_value_for_host(&g, MEDIA_STATE, Value::str(next));
    let _ = emit_media_session(ctx);
}

pub(crate) fn dispatch_media_action(ctx: &mut Ctx, action: &str) -> Js {
    let _host = enter_host(ctx);
    let actions_map = collections::root(ctx, MEDIA_ACTIONS);
    if let Ok(handler) = ctx.member_get(&actions_map, action) {
        if handler.is_callable() {
            let details = object(ctx, &[("action", Value::str(action))])?;
            let _ = ctx.invoke(handler, Undefined, &[details]);
            return Ok(Undefined);
        }
    }
    // Fallback to controlling active <audio>/<video> elements directly.
    if let Ok(els) = query(ctx, "video,audio") {
        for el in els {
            match action {
                "play" => {
                    let _ = invoke(ctx, &el, "play", &[]);
                }
                "pause" | "stop" => {
                    let _ = invoke(ctx, &el, "pause", &[]);
                }
                _ => {}
            }
        }
    }
    Ok(Undefined)
}

fn install_media_session_api(ctx: &mut Ctx, g: &Value, nav: &Value) -> Js<()> {
    ctx.set_realm_value_for_host(g, MEDIA_STATE, Value::str("none"));
    ctx.set_realm_value_for_host(g, MEDIA_META, Null);
    ctx.set_realm_value_for_host(g, MEDIA_ACTIONS, Value::Obj(ctx.new_object()));

    let meta_ctor = constructor(ctx, "MediaMetadata", 0, |ctx, obj, args| {
        let init = arg(args, 0);
        for key in ["title", "artist", "album"] {
            let val = if init.as_obj().is_some() {
                match ctx.member_get(init, key)? {
                    Undefined | Null => Value::str(""),
                    v => Value::str(ctx.coerce_string(&v)?),
                }
            } else {
                Value::str("")
            };
            ctx.member_set(obj, key, val)?;
        }
        let artwork = if init.as_obj().is_some() {
            let a = ctx.member_get(init, "artwork")?;
            if a.as_obj().is_some() {
                a
            } else {
                ctx.make_array(vec![])
            }
        } else {
            ctx.make_array(vec![])
        };
        ctx.member_set(obj, "artwork", artwork)?;
        Ok(Undefined)
    })?;
    hidden(ctx, g, "MediaMetadata", meta_ctor)?;

    let ms = Value::Obj(ctx.new_object());
    let get_meta = ctx.new_native_fn(
        "get metadata",
        0,
        Rc::new(|ctx, _, _| {
            Ok(ctx
                .realm_value_for_host(&ctx.global_this(), MEDIA_META)
                .unwrap_or(Null))
        }),
    );
    let set_meta = ctx.new_native_fn(
        "set metadata",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let v = arg(args, 0).clone();
            let g = ctx.global_this();
            ctx.set_realm_value_for_host(&g, MEDIA_META, v);
            emit_media_session(ctx)?;
            Ok(Undefined)
        }),
    );
    ctx.define_accessor_value(&ms, "metadata", Some(get_meta), Some(set_meta), true);

    let get_state = ctx.new_native_fn(
        "get playbackState",
        0,
        Rc::new(|ctx, _, _| {
            Ok(ctx
                .realm_value_for_host(&ctx.global_this(), MEDIA_STATE)
                .unwrap_or_else(|| Value::str("none")))
        }),
    );
    let set_state = ctx.new_native_fn(
        "set playbackState",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let s = ctx.coerce_string(arg(args, 0))?;
            if matches!(&*s, "none" | "paused" | "playing") {
                let g = ctx.global_this();
                ctx.set_realm_value_for_host(&g, MEDIA_STATE, Value::str(&*s));
                emit_media_session(ctx)?;
            }
            Ok(Undefined)
        }),
    );
    ctx.define_accessor_value(
        &ms,
        "playbackState",
        Some(get_state),
        Some(set_state),
        true,
    );

    let set_action = ctx.new_native_fn(
        "setActionHandler",
        2,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let action = ctx.coerce_string(arg(args, 0))?;
            let handler = arg(args, 1).clone();
            let map = collections::root(ctx, MEDIA_ACTIONS);
            if handler.is_callable() {
                ctx.member_set(&map, &action, handler)?;
            } else {
                ctx.member_set(&map, &action, Null)?;
            }
            emit_media_session(ctx)?;
            Ok(Undefined)
        }),
    );
    ctx.member_set(&ms, "setActionHandler", set_action)?;
    let set_pos = ctx.new_native_fn("setPositionState", 0, Rc::new(|_, _, _| Ok(Undefined)));
    ctx.member_set(&ms, "setPositionState", set_pos)?;
    ctx.member_set(nav, "mediaSession", ms)
}

// -------------------------------------------------------------------------------------------------
// Remote Media Devices (navigator.mediaDevices.getUserMedia / enumerateDevices)
// -------------------------------------------------------------------------------------------------

fn make_track(ctx: &mut Ctx, kind: &str, label: &str, stream_id: u64) -> Js {
    let track = object(
        ctx,
        &[
            ("kind", Value::str(kind)),
            ("label", Value::str(label)),
            ("id", Value::str(format!("{kind}-{stream_id}"))),
            ("enabled", Bool(true)),
            ("muted", Bool(false)),
            ("readyState", Value::str("live")),
        ],
    )?;
    let stop = ctx.new_native_fn(
        "stop",
        0,
        Rc::new(move |ctx, this, _| {
            let _host = enter_host(ctx);
            ctx.member_set(&this, "readyState", Value::str("ended"))?;
            if let Some(bridge) = host_context::media_device_bridge() {
                bridge.stop_stream(stream_id);
            }
            Ok(Undefined)
        }),
    );
    ctx.member_set(&track, "stop", stop)?;
    noop(ctx, &track, "addEventListener removeEventListener")?;
    Ok(track)
}

fn install_media_devices_api(ctx: &mut Ctx, nav: &Value) -> Js<()> {
    let devices = Value::Obj(ctx.new_object());
    let get_user_media = ctx.new_native_fn(
        "getUserMedia",
        1,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let constraints = arg(args, 0);
            let video = constraints.as_obj().is_some()
                && flag(ctx, constraints, "video").unwrap_or(false);
            let audio = constraints.as_obj().is_some()
                && flag(ctx, constraints, "audio").unwrap_or(false);
            if !video && !audio {
                let err = ctx.make_error(
                    "TypeError",
                    "At least one of audio and video must be requested",
                );
                return promise(ctx, Err(err));
            }
            let Some(bridge) = host_context::media_device_bridge() else {
                let err = exception(ctx, "NotAllowedError", "Media capture is unavailable.");
                return promise(ctx, Err(err));
            };
            let origin = page_origin(ctx);
            let grant = match bridge.open_stream(&origin, video, audio) {
                Ok(g) => g,
                Err(msg) => {
                    let err = exception(ctx, "NotAllowedError", &msg);
                    return promise(ctx, Err(err));
                }
            };
            let mut video_tracks = Vec::new();
            let mut audio_tracks = Vec::new();
            if grant.video {
                video_tracks.push(make_track(ctx, "video", &grant.video_label, grant.stream_id)?);
            }
            if grant.audio {
                audio_tracks.push(make_track(ctx, "audio", &grant.audio_label, grant.stream_id)?);
            }
            let mut all_tracks = Vec::with_capacity(video_tracks.len() + audio_tracks.len());
            all_tracks.extend(video_tracks.iter().cloned());
            all_tracks.extend(audio_tracks.iter().cloned());
            let all_arr = ctx.make_array(all_tracks);
            let vid_arr = ctx.make_array(video_tracks);
            let aud_arr = ctx.make_array(audio_tracks);
            let stream = object(
                ctx,
                &[
                    ("id", Value::str(format!("stream-{}", grant.stream_id))),
                    ("active", Bool(true)),
                ],
            )?;
            hidden(ctx, &stream, "__allTracks", all_arr)?;
            hidden(ctx, &stream, "__videoTracks", vid_arr)?;
            hidden(ctx, &stream, "__audioTracks", aud_arr)?;
            for (method, field_key) in [
                ("getTracks", "__allTracks"),
                ("getVideoTracks", "__videoTracks"),
                ("getAudioTracks", "__audioTracks"),
            ] {
                let f = ctx.new_native_fn(
                    method,
                    0,
                    Rc::new(move |ctx, this, _| {
                        let arr = ctx.member_get(&this, field_key)?;
                        invoke(ctx, &arr, "slice", &[])
                    }),
                );
                ctx.member_set(&stream, method, f)?;
            }
            noop(ctx, &stream, "addEventListener removeEventListener")?;
            promise(ctx, Ok(stream))
        }),
    );
    let enumerate = ctx.new_native_fn(
        "enumerateDevices",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let list = host_context::media_device_bridge()
                .map(|b| b.enumerate_devices())
                .unwrap_or_default();
            let mut out = Vec::with_capacity(list.len());
            for (kind, device_id, label) in list {
                out.push(object(
                    ctx,
                    &[
                        ("kind", Value::str(kind)),
                        ("deviceId", Value::str(device_id)),
                        ("label", Value::str(label)),
                        ("groupId", Value::str("remote-rdp")),
                    ],
                )?);
            }
            promise(ctx, Ok(ctx.make_array(out)))
        }),
    );
    ctx.member_set(&devices, "getUserMedia", get_user_media)?;
    ctx.member_set(&devices, "enumerateDevices", enumerate)?;
    noop(ctx, &devices, "addEventListener removeEventListener")?;
    ctx.member_set(nav, "mediaDevices", devices)
}

// -------------------------------------------------------------------------------------------------
// Remote WebAuthn API (PublicKeyCredential + navigator.credentials.create / get)
// -------------------------------------------------------------------------------------------------

fn install_webauthn_api(ctx: &mut Ctx, g: &Value, nav: &Value) -> Js<()> {
    let pkc = constructor(ctx, "PublicKeyCredential", 0, |_, _, _| Ok(Undefined))?;
    let iuvpaa = ctx.new_native_fn(
        "isUserVerifyingPlatformAuthenticatorAvailable",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let avail = host_context::webauthn_bridge()
                .is_some_and(|b| b.is_platform_available());
            promise(ctx, Ok(Bool(avail)))
        }),
    );
    ctx.member_set(&pkc, "isUserVerifyingPlatformAuthenticatorAvailable", iuvpaa)?;
    let cond = ctx.new_native_fn(
        "isConditionalMediationAvailable",
        0,
        Rc::new(|ctx, _, _| promise(ctx, Ok(Bool(false)))),
    );
    ctx.member_set(&pkc, "isConditionalMediationAvailable", cond)?;
    hidden(ctx, g, "PublicKeyCredential", pkc)?;

    let native_call = ctx.new_native_fn(
        "__webauthnCall",
        2,
        Rc::new(|ctx, _, args| {
            let _host = enter_host(ctx);
            let op = ctx.coerce_string(arg(args, 0))?;
            let json = ctx.coerce_string(arg(args, 1))?;
            let Some(bridge) = host_context::webauthn_bridge() else {
                return Err(exception(
                    ctx,
                    "NotSupportedError",
                    "Remote WebAuthn is unavailable.",
                ));
            };
            let origin = page_origin(ctx);
            let res = if &*op == "create" {
                bridge.create(&origin, &json)
            } else {
                bridge.get(&origin, &json)
            };
            match res {
                Ok(out_json) => Ok(Value::str(out_json)),
                Err(msg) => Err(exception(ctx, "NotAllowedError", &msg)),
            }
        }),
    );
    set_host_value(ctx, "__webauthnCall", native_call)?;

    // Helper functions stored in host-private JS to encode/decode ArrayBuffers <-> base64url
    // cleanly for the Rust WebAuthnBridge.
    let creds = Value::Obj(ctx.new_object());
    for op in ["create", "get"] {
        let op_name = op;
        let f = ctx.new_native_fn(
            op,
            1,
            Rc::new(move |ctx, _, args| {
                let _host = enter_host(ctx);
                let opts = arg(args, 0);
                if opts.as_obj().is_none() {
                    let err = ctx.make_error("TypeError", "Expected credential options");
                    return promise(ctx, Err(err));
                }
                let pk = ctx.member_get(opts, "publicKey")?;
                if pk.as_obj().is_none() {
                    let err = exception(ctx, "NotSupportedError", "Only publicKey credentials are supported");
                    return promise(ctx, Err(err));
                }
                let helper = eval_value(
                    ctx,
                    r#"(function(pk) {
                        function toB64Url(buf) {
                            if (!buf) return '';
                            var bytes = buf instanceof ArrayBuffer ? new Uint8Array(buf)
                                : ArrayBuffer.isView(buf) ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
                                : null;
                            if (!bytes) return '';
                            var bin = '';
                            for (var i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
                            return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
                        }
                        function clone(v) {
                            if (v instanceof ArrayBuffer || ArrayBuffer.isView(v)) return { __b64u: toB64Url(v) };
                            if (Array.isArray(v)) return v.map(clone);
                            if (v && typeof v === 'object') {
                                var out = {};
                                for (var k in v) {
                                    if (Object.prototype.hasOwnProperty.call(v, k)) out[k] = clone(v[k]);
                                }
                                return out;
                            }
                            return v;
                        }
                        return JSON.stringify(clone(pk));
                    })"#,
                )?;
                let encoded = ctx.invoke(helper, Undefined, &[pk])?;
                let result_json = match call(ctx, "__webauthnCall", &[Value::str(op_name), encoded]) {
                    Ok(v) => v,
                    Err(e) => return promise(ctx, Err(e)),
                };
                let decode = eval_value(
                    ctx,
                    r#"(function(raw) {
                        function fromB64Url(s) {
                            if (!s) return new ArrayBuffer(0);
                            s = s.replace(/-/g, '+').replace(/_/g, '/');
                            while (s.length % 4) s += '=';
                            var bin = atob(s);
                            var arr = new Uint8Array(bin.length);
                            for (var i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
                            return arr.buffer;
                        }
                        var data = JSON.parse(raw);
                        var resp = {};
                        if (data.response) {
                            if (data.response.clientDataJSON !== undefined) resp.clientDataJSON = fromB64Url(data.response.clientDataJSON);
                            if (data.response.attestationObject !== undefined) resp.attestationObject = fromB64Url(data.response.attestationObject);
                            if (data.response.authenticatorData !== undefined) resp.authenticatorData = fromB64Url(data.response.authenticatorData);
                            if (data.response.signature !== undefined) resp.signature = fromB64Url(data.response.signature);
                            if (data.response.userHandle !== undefined) resp.userHandle = data.response.userHandle ? fromB64Url(data.response.userHandle) : null;
                        }
                        var cred = {
                            id: data.id || '',
                            rawId: fromB64Url(data.rawId || data.id || ''),
                            type: 'public-key',
                            response: resp,
                            getClientExtensionResults: function() { return {}; }
                        };
                        return cred;
                    })"#,
                )?;
                let cred = ctx.invoke(decode, Undefined, &[result_json])?;
                promise(ctx, Ok(cred))
            }),
        );
        ctx.member_set(&creds, op, f)?;
    }
    ctx.member_set(nav, "credentials", creds)
}

// -------------------------------------------------------------------------------------------------
// IdleDetector & Navigator Languages & Timezone Override
// -------------------------------------------------------------------------------------------------

fn install_languages_and_idle(ctx: &mut Ctx, g: &Value, nav: &Value) -> Js<()> {
    let get_lang = ctx.new_native_fn(
        "get language",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let langs = host_context::configured_languages();
            Ok(Value::str(
                langs.first().map(String::as_str).unwrap_or("en-US"),
            ))
        }),
    );
    ctx.define_accessor_value(nav, "language", Some(get_lang), None, true);

    let get_langs = ctx.new_native_fn(
        "get languages",
        0,
        Rc::new(|ctx, _, _| {
            let _host = enter_host(ctx);
            let langs = host_context::configured_languages();
            Ok(ctx.make_array(langs.into_iter().map(Value::str).collect()))
        }),
    );
    ctx.define_accessor_value(nav, "languages", Some(get_langs), None, true);

    let idle_ctor = constructor(ctx, "IdleDetector", 0, |ctx, obj, _| {
        let get_user = ctx.new_native_fn(
            "get userState",
            0,
            Rc::new(|ctx, _, _| {
                let _host = enter_host(ctx);
                let (active, _) = host_context::idle_state();
                Ok(Value::str(if active { "active" } else { "idle" }))
            }),
        );
        let get_screen = ctx.new_native_fn(
            "get screenState",
            0,
            Rc::new(|ctx, _, _| {
                let _host = enter_host(ctx);
                let (_, unlocked) = host_context::idle_state();
                Ok(Value::str(if unlocked { "unlocked" } else { "locked" }))
            }),
        );
        ctx.define_accessor_value(obj, "userState", Some(get_user), None, true);
        ctx.define_accessor_value(obj, "screenState", Some(get_screen), None, true);
        let start = ctx.new_native_fn("start", 0, Rc::new(|ctx, _, _| promise(ctx, Ok(Undefined))));
        ctx.member_set(obj, "start", start)?;
        noop(ctx, obj, "addEventListener removeEventListener")?;
        Ok(Undefined)
    })?;
    let req_perm = ctx.new_native_fn(
        "requestPermission",
        0,
        Rc::new(|ctx, _, _| promise(ctx, Ok(Value::str("granted")))),
    );
    ctx.member_set(&idle_ctor, "requestPermission", req_perm)?;
    hidden(ctx, g, "IdleDetector", idle_ctor)?;
    Ok(())
}

/// Installs all embedder-backed Web APIs onto `window`, `document`, and `navigator`.
pub(crate) fn install(ctx: &mut Ctx) -> Js<()> {
    let g = ctx.global_this();
    methods(
        ctx,
        &g,
        &[("alert", 0), ("confirm", 0), ("prompt", 0), ("print", 0)],
        dialog_op,
    )?;
    let nav = global(ctx, "navigator")?;
    if nav.as_obj().is_some() {
        install_clipboard_api(ctx, &nav)?;
        install_permissions_api(ctx, &nav)?;
        install_geolocation_api(ctx, &nav)?;
        install_media_session_api(ctx, &g, &nav)?;
        install_media_devices_api(ctx, &nav)?;
        install_webauthn_api(ctx, &g, &nav)?;
        install_languages_and_idle(ctx, &g, &nav)?;
    }
    install_fullscreen_api(ctx)?;
    install_notification_api(ctx, &g)?;
    // Wire Intl.DateTimeFormat().resolvedOptions().timeZone using a native wrapper that can read
    // host_context::configured_timezone() without exposing any global helper.
    if let Ok(intl) = global(ctx, "Intl") {
        if intl.as_obj().is_some() {
            if let Ok(dtf) = ctx.member_get(&intl, "DateTimeFormat") {
                if let Ok(proto) = ctx.member_get(&dtf, "prototype") {
                    if let Ok(orig) = ctx.member_get(&proto, "resolvedOptions") {
                        if orig.is_callable() {
                            ctx.set_realm_value_for_host(&g, "remote.origResolvedOptions", orig);
                            let wrapped = ctx.new_native_fn(
                                "resolvedOptions",
                                0,
                                Rc::new(|ctx, this, args| {
                                    let _host = enter_host(ctx);
                                    let orig = collections::root(ctx, "remote.origResolvedOptions");
                                    let res = ctx.invoke(orig, this, args)?;
                                    if res.as_obj().is_some() {
                                        if let Some(tz) = host_context::configured_timezone() {
                                            ctx.member_set(&res, "timeZone", Value::str(tz))?;
                                        }
                                    }
                                    Ok(res)
                                }),
                            );
                            hidden(ctx, &proto, "resolvedOptions", wrapped)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
