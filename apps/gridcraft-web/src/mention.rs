//! The mention messages over `postMessage` (wasm): the `message` listener and the poster for
//! `gridcraft:mention-search`, `mention-send` and `mention-share` (MN1). The parent and origin
//! checks are those of `craft_web_host::Host::connect`: only the framing parent on this origin
//! is heard or answered. Nothing is logged but a refusal's reason, never a message.

use gridcraft_ui_egui::mentions::{MentionHost, MentionInbox, MentionOut};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;

use gridcraft_ui_egui::mentions::wire::{build, parse, wants};

/// The mention bridge to the framing parent, or `None` on an unframed page or a parent on
/// another origin (and in page mode, which has no mentions).
pub fn connect(ctx: egui::Context) -> Option<MentionHost> {
    let window = web_sys::window()?;
    let parent = window.parent().ok().flatten()?;
    if js_sys::Object::is(&parent, &window) {
        return None;
    }
    let origin = window.location().origin().ok()?;
    if origin.is_empty() || origin == "null" {
        return None;
    }
    // Reading another origin's location throws, which is `None` too.
    if parent.location().origin().ok()? != origin {
        return None;
    }
    let inbox = MentionInbox::default();
    let (from, expect, deliver) = (parent.clone(), origin.clone(), inbox.clone());
    let on_message = Closure::<dyn Fn(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
        if event.origin() != expect || !event.source().is_some_and(|s| js_sys::Object::is(&s, &from)) {
            return;
        }
        let data = event.data();
        let Some(kind) = js_sys::Reflect::get(&data, &"type".into()).ok().and_then(|t| t.as_string()) else { return };
        if !wants(&kind) {
            return;
        }
        let Some(json) = js_sys::JSON::stringify(&data).ok().and_then(|s| s.as_string()) else { return };
        if let Some(message) = parse(&json) {
            deliver.lock().unwrap_or_else(|e| e.into_inner()).push(message);
            ctx.request_repaint();
        }
    });
    window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref()).ok()?;
    on_message.forget();
    let post = Box::new(move |out: &MentionOut| {
        let message = js_sys::JSON::parse(&build(out)).map_err(|_| "couldn't build the message".to_string())?;
        parent.post_message(&message, &origin).map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))
    });
    Some(MentionHost { post, inbox, doc: None })
}
