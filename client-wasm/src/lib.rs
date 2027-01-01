use js_sys::{ArrayBuffer, Function, Reflect, Uint8Array};
use protocol::{
    decode, encode, AirHockeyHudState, AirHockeyInput, ClientMessage, GameHudSnapshot, GameInput,
    GameOptionKind, GameOptionValue, LobbyPhase, LobbySnapshot, MatchOutcome, PlayerId, PlayerRole,
    ServerMessage, Side, TouchLayoutSpec, PROTOCOL_VERSION,
};
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{
    BinaryType, CanvasRenderingContext2d, Document, Element, Event, HtmlButtonElement,
    HtmlCanvasElement, HtmlElement, HtmlInputElement, MessageEvent, PointerEvent, UrlSearchParams,
    WebSocket, Window,
};

struct ControllerState {
    ws: WebSocket,
    player_id: Option<PlayerId>,
    role: Option<PlayerRole>,
    needs_name: bool,
    layout: TouchLayoutSpec,
    lobby: Option<LobbySnapshot>,
    hud: Option<AirHockeyHudState>,
    hud_hint: String,
    outcome: Option<MatchOutcome>,
    error_banner: Option<String>,
    // Air Hockey touch state (coalesced & flushed on rAF)
    active_pointer_id: Option<i32>,
    touch_x: f32,
    touch_y: f32,
    touching: bool,
    dirty_touch: bool,
    input_seq: u32,
    raf_running: bool,
}

impl ControllerState {
    fn send(&self, msg: &ClientMessage) {
        if self.ws.ready_state() != WebSocket::OPEN {
            return;
        }
        if let Ok(bytes) = encode(msg) {
            let _ = self.ws.send_with_u8_array(&bytes);
        }
    }

    fn is_host(&self) -> bool {
        self.role == Some(PlayerRole::Host)
    }
}

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    let win = window()?;
    let doc = document(&win)?;
    let token = read_query_token(&win);
    let reconnect_id = load_reconnect_id(&win);

    if token.is_empty() && reconnect_id.is_none() {
        render_static_message(
            &doc,
            "Scan the QR code on your TV",
            "Open your phone camera and scan the Host or Invite QR code displayed on the TV.",
        );
        return Ok(());
    }

    let ws_url = build_ws_url(&win)?;
    let ws = WebSocket::new(&ws_url)?;
    ws.set_binary_type(BinaryType::Arraybuffer);

    let state = Rc::new(RefCell::new(ControllerState {
        ws: ws.clone(),
        player_id: None,
        role: None,
        needs_name: true,
        layout: TouchLayoutSpec::LobbyOnly,
        lobby: None,
        hud: None,
        hud_hint: String::new(),
        outcome: None,
        error_banner: None,
        active_pointer_id: None,
        touch_x: 0.5,
        touch_y: 0.5,
        touching: false,
        dirty_touch: false,
        input_seq: 0,
        raf_running: false,
    }));

    // onopen -> send Hello
    {
        let state = Rc::clone(&state);
        let token = token.clone();
        let reconnect_id = reconnect_id.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            let st = state.borrow();
            st.send(&ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                token: token.clone(),
                reconnect_id: reconnect_id.clone(),
            });
        });
        ws.set_onopen(Some(cb.as_ref().unchecked_ref()));
        cb.forget();
    }

    // onmessage -> decode ServerMessage
    {
        let state = Rc::clone(&state);
        let cb = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Ok(buf) = e.data().dyn_into::<ArrayBuffer>() else {
                return;
            };
            let bytes = Uint8Array::new(&buf).to_vec();
            let Ok(msg) = decode::<ServerMessage>(&bytes) else {
                return;
            };
            handle_server_message(&state, msg);
        });
        ws.set_onmessage(Some(cb.as_ref().unchecked_ref()));
        cb.forget();
    }

    // onclose
    {
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Ok(win) = window() {
                if let Ok(doc) = document(&win) {
                    render_static_message(
                        &doc,
                        "Disconnected",
                        "Connection to CouchDeck closed. Reload or scan the TV QR code again.",
                    );
                }
            }
        });
        ws.set_onclose(Some(cb.as_ref().unchecked_ref()));
        cb.forget();
    }

    render_static_message(&doc, "Connecting...", "Joining CouchDeck session...");
    Ok(())
}

fn handle_server_message(state: &Rc<RefCell<ControllerState>>, msg: ServerMessage) {
    let mut needs_full_render = true;

    {
        let mut st = state.borrow_mut();
        match msg {
            ServerMessage::Welcome {
                player_id,
                role,
                reconnect_id,
                needs_name,
                layout,
            } => {
                st.player_id = Some(player_id);
                st.role = Some(role);
                st.needs_name = needs_name;
                st.layout = layout;
                st.error_banner = None;
                if let Ok(win) = window() {
                    save_reconnect_id(&win, &reconnect_id);
                }
            }
            ServerMessage::LobbyUpdate(lobby) => {
                if lobby.phase != LobbyPhase::Playing {
                    st.layout = TouchLayoutSpec::LobbyOnly;
                }
                if let Some(pid) = st.player_id {
                    if let Some(me) = lobby.players.iter().find(|p| p.id == pid) {
                        st.role = Some(me.role);
                    }
                }
                st.lobby = Some(lobby);
                st.error_banner = None;
            }
            ServerMessage::GameStarted {
                layout, hud_hint, ..
            } => {
                st.layout = layout;
                st.hud_hint = hud_hint;
                st.outcome = None;
                st.error_banner = None;
            }
            ServerMessage::GameHudUpdate(GameHudSnapshot::AirHockey(hud)) => {
                st.hud = Some(hud);
                needs_full_render = false;
            }
            ServerMessage::MatchEnded(outcome) => {
                st.outcome = Some(outcome);
                st.touching = false;
                st.active_pointer_id = None;
            }
            ServerMessage::Pong { .. } => {
                needs_full_render = false;
            }
            ServerMessage::Error { message } => {
                st.error_banner = Some(message);
            }
        }
    }

    if needs_full_render {
        render_app(state);
    } else {
        update_live_hud(state);
    }
}

fn render_app(state: &Rc<RefCell<ControllerState>>) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(root) = doc.get_element_by_id("app") else {
        return;
    };

    let (needs_name, phase, layout, error_banner) = {
        let st = state.borrow();
        let phase = st
            .lobby
            .as_ref()
            .map(|l| l.phase)
            .unwrap_or(LobbyPhase::AwaitingHost);
        (
            st.needs_name,
            phase,
            st.layout.clone(),
            st.error_banner.clone(),
        )
    };

    root.set_inner_html("");

    if let Some(err) = error_banner {
        if let Ok(banner) = doc.create_element("div") {
            banner.set_class_name("error-banner");
            banner.set_text_content(Some(&err));
            let _ = root.append_child(&banner);
        }
    }

    if needs_name {
        render_name_entry(&doc, &root, state);
        return;
    }

    match phase {
        LobbyPhase::Playing => {
            if let TouchLayoutSpec::AirHockeyPad { side } = layout {
                render_air_hockey_pad(&doc, &root, state, side);
            } else {
                render_lobby_view(&doc, &root, state);
            }
        }
        LobbyPhase::PostGame => render_post_game(&doc, &root, state),
        LobbyPhase::AwaitingHost | LobbyPhase::Lobby => render_lobby_view(&doc, &root, state),
    }
}

fn render_name_entry(doc: &Document, root: &Element, state: &Rc<RefCell<ControllerState>>) {
    let role_label = if state.borrow().is_host() {
        "You are the HOST"
    } else {
        "Joining as Player"
    };

    let card = doc.create_element("section").unwrap();
    card.set_class_name("card");
    card.set_inner_html(&format!(
        "<h1 class=\"title\">COUCHDECK</h1>\
         <p class=\"badge\">{}</p>\
         <label class=\"label\" for=\"name-input\">Display Name</label>\
         <input id=\"name-input\" class=\"text-input\" maxlength=\"16\" placeholder=\"Enter your name\" autocomplete=\"nickname\" />\
         <button id=\"join-btn\" class=\"btn btn-primary\">Enter Lobby</button>",
        role_label
    ));
    let _ = root.append_child(&card);

    if let Some(btn) = doc.get_element_by_id("join-btn") {
        let state = Rc::clone(state);
        let doc_clone = doc.clone();
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            trigger_immersive_mode();
            let Some(el) = doc_clone.get_element_by_id("name-input") else {
                return;
            };
            let Ok(input) = el.dyn_into::<HtmlInputElement>() else {
                return;
            };
            let name = input.value().trim().to_string();
            if name.is_empty() {
                return;
            }
            {
                let mut st = state.borrow_mut();
                st.needs_name = false;
                st.send(&ClientMessage::SetName { name });
            }
            render_app(&state);
        });
        let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn render_lobby_view(doc: &Document, root: &Element, state: &Rc<RefCell<ControllerState>>) {
    let (is_host, lobby) = {
        let st = state.borrow();
        (st.is_host(), st.lobby.clone())
    };
    let Some(lobby) = lobby else {
        render_static_message(doc, "Lobby", "Waiting for lobby state...");
        return;
    };

    let card = doc.create_element("section").unwrap();
    card.set_class_name("card");

    let mut players_html = String::new();
    for p in &lobby.players {
        let badge = if p.role == PlayerRole::Host {
            "HOST"
        } else {
            "PLAYER"
        };
        players_html.push_str(&format!(
            "<li class=\"player-row\"><span>{}</span><span class=\"pill\">{}</span></li>",
            escape_html(&p.name),
            badge
        ));
    }

    card.set_inner_html(&format!(
        "<div class=\"header-row\">\
           <h1 class=\"title-sm\">COUCHDECK</h1>\
           <span class=\"pill\">{}</span>\
         </div>\
         <h2 class=\"section-title\">Game: {}</h2>\
         <ul class=\"player-list\">{}</ul>",
        if is_host { "HOST" } else { "PLAYER" },
        escape_html(lobby.selected_game.display_name()),
        players_html
    ));

    // Host pre-game configuration panel generated dynamically from MinigameMetadata.options
    if is_host {
        if let Some(meta) = lobby
            .available_games
            .iter()
            .find(|g| g.id == lobby.selected_game)
        {
            let opts_box = doc.create_element("div").unwrap();
            opts_box.set_class_name("options-box");

            for spec in &meta.options {
                let current_val = lobby
                    .current_options
                    .get(&spec.key)
                    .cloned()
                    .unwrap_or_else(|| spec.default_value());

                if let (
                    GameOptionKind::IntRange {
                        min,
                        max,
                        step,
                        unit,
                        ..
                    },
                    GameOptionValue::Int(val),
                ) = (&spec.kind, current_val)
                {
                    let row = doc.create_element("div").unwrap();
                    row.set_class_name("option-row");
                    row.set_inner_html(&format!(
                        "<div class=\"opt-meta\">\
                           <div class=\"opt-label\">{}</div>\
                           <div class=\"opt-desc\">{}</div>\
                         </div>",
                        escape_html(&spec.label),
                        escape_html(&spec.description)
                    ));

                    let ctrl = doc.create_element("div").unwrap();
                    ctrl.set_class_name("stepper");

                    let minus: HtmlButtonElement =
                        doc.create_element("button").unwrap().dyn_into().unwrap();
                    minus.set_class_name("btn-step");
                    minus.set_text_content(Some("-"));
                    minus.set_disabled(val - *step < *min);
                    {
                        let state = Rc::clone(state);
                        let key = spec.key.clone();
                        let next_v = (val - *step).max(*min);
                        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                            state.borrow().send(&ClientMessage::SetOption {
                                key: key.clone(),
                                value: GameOptionValue::Int(next_v),
                            });
                        });
                        let _ = minus
                            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
                        cb.forget();
                    }

                    let readout = doc.create_element("span").unwrap();
                    readout.set_class_name("step-val");
                    readout.set_text_content(Some(&format!("{}{}", val, unit)));

                    let plus: HtmlButtonElement =
                        doc.create_element("button").unwrap().dyn_into().unwrap();
                    plus.set_class_name("btn-step");
                    plus.set_text_content(Some("+"));
                    plus.set_disabled(val + *step > *max);
                    {
                        let state = Rc::clone(state);
                        let key = spec.key.clone();
                        let next_v = (val + *step).min(*max);
                        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                            state.borrow().send(&ClientMessage::SetOption {
                                key: key.clone(),
                                value: GameOptionValue::Int(next_v),
                            });
                        });
                        let _ = plus
                            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
                        cb.forget();
                    }

                    let _ = ctrl.append_child(&minus);
                    let _ = ctrl.append_child(&readout);
                    let _ = ctrl.append_child(&plus);
                    let _ = row.append_child(&ctrl);
                    let _ = opts_box.append_child(&row);
                }
            }
            let _ = card.append_child(&opts_box);
        }

        // Toggle Invite QR button
        let qr_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
        qr_btn.set_class_name("btn btn-secondary");
        qr_btn.set_text_content(Some(if lobby.invite_qr_visible {
            "Hide Invite QR on TV"
        } else {
            "Show Invite QR on TV"
        }));
        {
            let state = Rc::clone(state);
            let next_visible = !lobby.invite_qr_visible;
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                state.borrow().send(&ClientMessage::ToggleInviteQr {
                    visible: next_visible,
                });
            });
            let _ = qr_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        let _ = card.append_child(&qr_btn);

        // Start Match button
        let start_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        start_btn.set_class_name("btn btn-primary");
        start_btn.set_disabled(!lobby.can_start);
        start_btn.set_text_content(Some(
            lobby.start_block_reason.as_deref().unwrap_or("Start Match"),
        ));
        {
            let state = Rc::clone(state);
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                trigger_immersive_mode();
                state.borrow().send(&ClientMessage::StartGame);
            });
            let _ =
                start_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
        }
        let _ = card.append_child(&start_btn);
    } else {
        let note = doc.create_element("p").unwrap();
        note.set_class_name("hint");
        note.set_text_content(Some("Waiting for Host to configure and start the match..."));
        let _ = card.append_child(&note);
    }

    let _ = root.append_child(&card);
}

fn render_air_hockey_pad(
    doc: &Document,
    root: &Element,
    state: &Rc<RefCell<ControllerState>>,
    side: Side,
) {
    let wrap = doc.create_element("div").unwrap();
    wrap.set_class_name("pad-shell");

    let side_name = match side {
        Side::Left => "LEFT MALLET (CYAN)",
        Side::Right => "RIGHT MALLET (MAGENTA)",
    };

    let hud = doc.create_element("div").unwrap();
    hud.set_id("live-hud");
    hud.set_class_name("pad-hud");
    hud.set_text_content(Some(side_name));
    let _ = wrap.append_child(&hud);

    let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
    canvas.set_id("touch-pad");
    canvas.set_class_name(match side {
        Side::Left => "touch-pad side-left",
        Side::Right => "touch-pad side-right",
    });
    let _ = wrap.append_child(&canvas);
    let _ = root.append_child(&wrap);

    // Pointer event capture with latest-sample coalescing
    attach_pointer_handlers(&canvas, state);
    ensure_raf_loop(state, side);
    update_live_hud(state);
}

/// Centered touch sensitivity gain: inner 80% of the touch pad maps to 100%
/// of the player's half, improving reach and avoiding Android edge-swipe zones.
const TOUCH_SENSITIVITY_GAIN: f32 = 1.25;

fn apply_touch_sensitivity(raw_norm: f32) -> f32 {
    (0.5 + (raw_norm - 0.5) * TOUCH_SENSITIVITY_GAIN).clamp(0.0, 1.0)
}

fn attach_pointer_handlers(canvas: &HtmlCanvasElement, state: &Rc<RefCell<ControllerState>>) {
    let update_from_event =
        |canvas: &HtmlCanvasElement, st: &mut ControllerState, ev: &PointerEvent| {
            let rect = canvas.get_bounding_client_rect();
            let w = rect.width().max(1.0);
            let h = rect.height().max(1.0);
            let raw_x = ((ev.client_x() as f64 - rect.left()) / w) as f32;
            let raw_y = ((ev.client_y() as f64 - rect.top()) / h) as f32;
            st.touch_x = apply_touch_sensitivity(raw_x);
            st.touch_y = apply_touch_sensitivity(raw_y);
            st.touching = true;
            st.dirty_touch = true;
        };

    // pointerdown (flushes immediately so first contact has zero rAF delay)
    {
        let state = Rc::clone(state);
        let c = canvas.clone();
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            ev.prevent_default();
            let _ = c.set_pointer_capture(ev.pointer_id());
            let mut st = state.borrow_mut();
            st.active_pointer_id = Some(ev.pointer_id());
            update_from_event(&c, &mut st, &ev);
            if st.ws.buffered_amount() == 0 {
                st.input_seq = st.input_seq.wrapping_add(1);
                let input = AirHockeyInput {
                    seq: st.input_seq,
                    x: st.touch_x,
                    y: st.touch_y,
                    touching: true,
                };
                st.send(&ClientMessage::GameInput(GameInput::AirHockey(input)));
                st.dirty_touch = false;
            }
        });
        let _ = canvas.add_event_listener_with_callback("pointerdown", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // pointermove
    {
        let state = Rc::clone(state);
        let c = canvas.clone();
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            ev.prevent_default();
            let mut st = state.borrow_mut();
            if st.active_pointer_id == Some(ev.pointer_id()) {
                update_from_event(&c, &mut st, &ev);
            }
        });
        let _ = canvas.add_event_listener_with_callback("pointermove", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // pointerup / pointercancel
    for evt_name in ["pointerup", "pointercancel"] {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            let mut st = state.borrow_mut();
            if st.active_pointer_id == Some(ev.pointer_id()) {
                st.active_pointer_id = None;
                st.touching = false;
                st.dirty_touch = true;
            }
        });
        let _ = canvas.add_event_listener_with_callback(evt_name, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn ensure_raf_loop(state: &Rc<RefCell<ControllerState>>, side: Side) {
    if state.borrow().raf_running {
        return;
    }
    state.borrow_mut().raf_running = true;

    type RafCallback = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;
    let f: RafCallback = Rc::new(RefCell::new(None));
    let g = Rc::clone(&f);
    let state_loop = Rc::clone(state);

    *g.borrow_mut() = Some(Closure::new(move || {
        let still_playing = {
            let mut st = state_loop.borrow_mut();
            let is_pad = matches!(st.layout, TouchLayoutSpec::AirHockeyPad { .. });
            if !is_pad {
                st.raf_running = false;
                false
            } else {
                // Backpressure guard: drop stale samples if socket send queue is non-empty.
                if st.dirty_touch && st.ws.buffered_amount() == 0 {
                    st.input_seq = st.input_seq.wrapping_add(1);
                    let input = AirHockeyInput {
                        seq: st.input_seq,
                        x: st.touch_x,
                        y: st.touch_y,
                        touching: st.touching,
                    };
                    st.send(&ClientMessage::GameInput(GameInput::AirHockey(input)));
                    st.dirty_touch = false;
                }
                draw_touch_pad(st.touch_x, st.touch_y, st.touching, side);
                true
            }
        };

        if still_playing {
            if let Ok(win) = window() {
                if let Some(cb) = f.borrow().as_ref() {
                    let _ = win.request_animation_frame(cb.as_ref().unchecked_ref());
                }
            }
        }
    }));

    if let Ok(win) = window() {
        if let Some(cb) = g.borrow().as_ref() {
            let _ = win.request_animation_frame(cb.as_ref().unchecked_ref());
        }
    }
}

fn draw_touch_pad(nx: f32, ny: f32, touching: bool, side: Side) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(el) = doc.get_element_by_id("touch-pad") else {
        return;
    };
    let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
        return;
    };

    let rect = canvas.get_bounding_client_rect();
    let w = (rect.width() as u32).max(1);
    let h = (rect.height() as u32).max(1);
    if canvas.width() != w || canvas.height() != h {
        canvas.set_width(w);
        canvas.set_height(h);
    }

    let Ok(Some(ctx_obj)) = canvas.get_context("2d") else {
        return;
    };
    let Ok(ctx) = ctx_obj.dyn_into::<CanvasRenderingContext2d>() else {
        return;
    };

    ctx.set_fill_style_str("#0b1224");
    ctx.fill_rect(0.0, 0.0, w as f64, h as f64);

    // Subtle inner active-zone guide reflecting TOUCH_SENSITIVITY_GAIN
    let margin = (1.0 - (1.0 / TOUCH_SENSITIVITY_GAIN as f64)) * 0.5;
    let gx = (w as f64) * margin;
    let gy = (h as f64) * margin;
    let gw = (w as f64) * (1.0 - 2.0 * margin);
    let gh = (h as f64) * (1.0 - 2.0 * margin);
    ctx.set_stroke_style_str("#1e293b");
    ctx.set_line_width(2.0);
    ctx.stroke_rect(gx, gy, gw, gh);

    // Subtle centerline indicator along right edge (for Left player) or left edge (for Right player)
    let accent = match side {
        Side::Left => "#22d3ee",
        Side::Right => "#f43f5e",
    };
    ctx.set_fill_style_str(accent);
    match side {
        Side::Left => ctx.fill_rect(gx + gw - 5.0, gy, 5.0, gh),
        Side::Right => ctx.fill_rect(gx, gy, 5.0, gh),
    }

    // Touch mallet reticle mapped inside the active-zone guide
    let px = gx + (nx as f64) * gw;
    let py = gy + (ny as f64) * gh;
    let r = if touching { 42.0 } else { 30.0 };

    ctx.begin_path();
    let _ = ctx.arc(px, py, r, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str(if touching { accent } else { "#334155" });
    ctx.fill();

    ctx.begin_path();
    let _ = ctx.arc(px, py, r * 0.45, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str("#f8fafc");
    ctx.fill();
}

fn update_live_hud(state: &Rc<RefCell<ControllerState>>) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(el) = doc.get_element_by_id("live-hud") else {
        return;
    };
    let st = state.borrow();
    if let Some(hud) = &st.hud {
        let secs = hud.remaining_secs.ceil().max(0.0) as u32;
        el.set_text_content(Some(&format!(
            "{} {} - {} {}   |   {:02}:{:02}",
            hud.left_name,
            hud.score_left,
            hud.score_right,
            hud.right_name,
            secs / 60,
            secs % 60
        )));
    }
}

fn render_post_game(doc: &Document, root: &Element, state: &Rc<RefCell<ControllerState>>) {
    let (is_host, summary) = {
        let st = state.borrow();
        let s = st
            .outcome
            .as_ref()
            .map(|o| o.summary.clone())
            .unwrap_or_else(|| "Match complete!".into());
        (st.is_host(), s)
    };

    let card = doc.create_element("section").unwrap();
    card.set_class_name("card");
    card.set_inner_html(&format!(
        "<h1 class=\"title\">MATCH OVER</h1>\
         <p class=\"result-text\">{}</p>",
        escape_html(&summary)
    ));

    if is_host {
        let btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
        btn.set_class_name("btn btn-primary");
        btn.set_text_content(Some("Back to Lobby"));
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state.borrow().send(&ClientMessage::ReturnToLobby);
        });
        let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
        let _ = card.append_child(&btn);
    } else {
        let p = doc.create_element("p").unwrap();
        p.set_class_name("hint");
        p.set_text_content(Some("Waiting for Host to return to lobby..."));
        let _ = card.append_child(&p);
    }

    let _ = root.append_child(&card);
}

fn render_static_message(doc: &Document, title: &str, body: &str) {
    if let Some(root) = doc.get_element_by_id("app") {
        root.set_inner_html(&format!(
            "<section class=\"card\"><h1 class=\"title\">{}</h1><p class=\"hint\">{}</p></section>",
            escape_html(title),
            escape_html(body)
        ));
    }
}

fn trigger_immersive_mode() {
    if let Ok(win) = window() {
        if let Ok(func_val) = Reflect::get(&win, &JsValue::from_str("__couchdeckEnterImmersive")) {
            if let Ok(func) = func_val.dyn_into::<Function>() {
                let _ = func.call0(&win);
            }
        }
    }
}

fn window() -> Result<Window, JsValue> {
    web_sys::window().ok_or_else(|| JsValue::from_str("no global window"))
}

fn document(win: &Window) -> Result<Document, JsValue> {
    win.document()
        .ok_or_else(|| JsValue::from_str("no document"))
}

fn read_query_token(win: &Window) -> String {
    let search = win.location().search().unwrap_or_default();
    UrlSearchParams::new_with_str(&search)
        .ok()
        .and_then(|p| p.get("token"))
        .unwrap_or_default()
}

fn load_reconnect_id(win: &Window) -> Option<String> {
    win.session_storage()
        .ok()
        .flatten()
        .and_then(|s| s.get_item("couchdeck_reconnect_id").ok().flatten())
}

fn save_reconnect_id(win: &Window, rid: &str) {
    if let Ok(Some(s)) = win.session_storage() {
        let _ = s.set_item("couchdeck_reconnect_id", rid);
    }
}

fn build_ws_url(win: &Window) -> Result<String, JsValue> {
    let loc = win.location();
    let proto = if loc.protocol()? == "https:" {
        "wss:"
    } else {
        "ws:"
    };
    let host = loc.host()?;
    Ok(format!("{}//{}/ws", proto, host))
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// Keep HtmlElement import used cleanly when needed by DOM helpers
#[allow(dead_code)]
fn _touch_html_element(_el: &HtmlElement) {}
