//! The page around the canvas: `localStorage`, the pairing form, the status attributes tests
//! and screen readers can read, and `fetch` for the fonts. All of it is plain DOM; the editor
//! itself draws on the canvas (`taco-platform-web`).

use js_sys::{Promise, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Document, Element, HtmlButtonElement, HtmlInputElement, KeyboardEvent, Response, Storage};

pub fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

pub fn document() -> Document {
    window().document().expect("a document")
}

pub fn storage() -> Result<Storage, String> {
    window()
        .local_storage()
        .ok()
        .flatten()
        .ok_or_else(|| "localStorage is not available in this browser (a private window may block it)".to_owned())
}

/// Where the page is in its start, as `data-taco-phase` on `<html>`: `pairing`, `connecting`,
/// `loading`, `ready` or `failed`, with a sentence in `data-taco-note`.
pub fn set_phase(phase: &str, note: &str) {
    if let Some(root) = document().document_element() {
        let _ = root.set_attribute("data-taco-phase", phase);
        let _ = root.set_attribute("data-taco-note", note);
    }
}

/// A named fact about the running page (`data-taco-<name>` on `<html>`), for tests and for the
/// person who wants to know why nothing happens.
pub fn set_fact(name: &str, value: &str) {
    if let Some(root) = document().document_element() {
        let _ = root.set_attribute(&format!("data-taco-{name}"), value);
    }
}

/// The pairing code in `?code=` of the address, if there is one; the parameter is removed from the
/// address bar and the history entry so the code is not kept there.
pub fn take_code_from_url() -> Option<String> {
    let location = window().location();
    let params = web_sys::UrlSearchParams::new_with_str(&location.search().ok()?).ok()?;
    let code = params.get("code").filter(|c| !c.trim().is_empty())?;
    params.delete("code");
    let rest = params.to_string().as_string().unwrap_or_default();
    let path = location.pathname().unwrap_or_else(|_| "/".into());
    let clean = if rest.is_empty() { path } else { format!("{path}?{rest}") };
    if let Ok(history) = window().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&clean));
    }
    Some(code.trim().to_owned())
}

pub fn pointer_is_coarse() -> bool {
    window().match_media("(pointer: coarse)").ok().flatten().is_some_and(|m| m.matches())
}

pub async fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let response: Response = JsFuture::from(window().fetch_with_str(url))
        .await
        .map_err(|e| format!("{url}: {e:?}"))?
        .dyn_into()
        .map_err(|_| format!("{url}: not a response"))?;
    if !response.ok() {
        return Err(format!("{url}: HTTP {}", response.status()));
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(|e| format!("{url}: {e:?}"))?)
        .await
        .map_err(|e| format!("{url}: {e:?}"))?;
    Ok(Uint8Array::new(&buffer).to_vec())
}

fn element(doc: &Document, tag: &str) -> Element {
    doc.create_element(tag).expect("create an element")
}

/// Shows the pairing form and resolves with the code the person typed or pasted. `note` is the
/// reason the form is shown again (a code that did not work). The form takes its own keystrokes
/// (`data-taco-native`), which the editor's keyboard handling leaves alone.
pub async fn ask_for_code(note: Option<&str>) -> Result<String, JsValue> {
    let doc = document();
    let body = doc.body().expect("a body");
    let panel = element(&doc, "main");
    panel.set_id("taco-pair");
    let _ = panel.set_attribute("data-taco-native", "");
    let _ = panel.set_attribute("aria-label", "Pair this browser");
    let title = element(&doc, "h1");
    title.set_text_content(Some("Pair this browser"));
    let help = element(&doc, "p");
    help.set_text_content(Some(
        "Start the node with --web-pair-secs and paste the code from pair.code in its group directory. \
         The code works once. This browser keeps its own key and shows it to nobody.",
    ));
    let label = element(&doc, "label");
    label.set_text_content(Some("Pairing code"));
    let _ = label.set_attribute("for", "taco-pair-code");
    let input: HtmlInputElement = element(&doc, "input").unchecked_into();
    input.set_id("taco-pair-code");
    input.set_type("text");
    let _ = input.set_attribute("autocomplete", "off");
    let _ = input.set_attribute("spellcheck", "false");
    let button: HtmlButtonElement = element(&doc, "button").unchecked_into();
    button.set_id("taco-pair-submit");
    button.set_text_content(Some("Pair"));
    let message = element(&doc, "p");
    message.set_id("taco-pair-message");
    let _ = message.set_attribute("role", "status");
    message.set_text_content(note);
    for child in [&title, &help, &label, input.as_ref(), button.as_ref(), &message] {
        let _ = panel.append_child(child);
    }
    let _ = body.append_child(&panel);
    let _ = input.focus();

    let (input2, button2, panel2) = (input.clone(), button.clone(), panel.clone());
    let promise = Promise::new(&mut |resolve, _reject| {
        let submit = {
            let (input, resolve) = (input2.clone(), resolve.clone());
            Closure::<dyn FnMut()>::new(move || {
                let code = input.value();
                if !code.trim().is_empty() {
                    let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(code.trim()));
                }
            })
        };
        let _ = button2.add_event_listener_with_callback("click", submit.as_ref().unchecked_ref());
        submit.forget();
        let enter = {
            let (input, resolve) = (input2.clone(), resolve.clone());
            Closure::<dyn FnMut(KeyboardEvent)>::new(move |e: KeyboardEvent| {
                if e.key() == "Enter" {
                    let code = input.value();
                    if !code.trim().is_empty() {
                        let _ = resolve.call1(&JsValue::NULL, &JsValue::from_str(code.trim()));
                    }
                }
            })
        };
        let _ = input2.add_event_listener_with_callback("keydown", enter.as_ref().unchecked_ref());
        enter.forget();
        let _ = &panel2;
    });
    let code = JsFuture::from(promise).await;
    panel.remove();
    code?.as_string().ok_or_else(|| JsValue::from_str("no code"))
}
