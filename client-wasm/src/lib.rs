use js_sys::{ArrayBuffer, Function, Reflect, Uint8Array};
use protocol::tracks::{build_track, TRACK_WORLD_HALF_H, TRACK_WORLD_HALF_W};
use protocol::{
    decode, encode, AirHockeyInput, CarColor, ClientMessage, GameHudSnapshot, GameId, GameInput,
    GameOptionKind, GameOptionValue, LobbyPhase, LobbySnapshot, MatchOutcome, PlayerId, PlayerRole,
    RacePhase, ServerMessage, Side, TopDownRacerInput, TouchLayoutSpec, PROTOCOL_VERSION,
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
    hud: Option<GameHudSnapshot>,
    hud_hint: String,
    outcome: Option<MatchOutcome>,
    error_banner: Option<String>,
    confirm_stop_engine: bool,
    // Air Hockey touch state (coalesced & flushed on rAF)
    active_pointer_id: Option<i32>,
    touch_x: f32,
    touch_y: f32,
    touching: bool,
    dirty_touch: bool,
    // Top-Down Racer independent multi-touch state
    throttle_pointer_id: Option<i32>,
    steer_pointer_id: Option<i32>,
    racer_throttle: f32,
    racer_steer: f32,
    dirty_racer: bool,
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

    fn flush_racer_input(&mut self) {
        if self.ws.buffered_amount() == 0 {
            self.input_seq = self.input_seq.wrapping_add(1);
            let input = TopDownRacerInput {
                seq: self.input_seq,
                throttle: self.racer_throttle,
                steer: self.racer_steer,
            };
            self.send(&ClientMessage::GameInput(GameInput::TopDownRacer(input)));
            self.dirty_racer = false;
        }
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
        confirm_stop_engine: false,
        active_pointer_id: None,
        touch_x: 0.5,
        touch_y: 0.5,
        touching: false,
        dirty_touch: false,
        throttle_pointer_id: None,
        steer_pointer_id: None,
        racer_throttle: 0.0,
        racer_steer: 0.0,
        dirty_racer: false,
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
            trigger_unlock_orientation();
            if let Ok(win) = window() {
                if let Ok(doc) = document(&win) {
                    if let Some(root) = doc.get_element_by_id("app") {
                        root.set_inner_html(
                            "<section class=\"card\">\
                               <h1 class=\"title\">COUCHDECK</h1>\
                               <p class=\"hint\">Disconnected or display turned off (standby).</p>\
                               <a class=\"btn btn-secondary\" style=\"text-align:center;text-decoration:none;\" href=\"/\">Open Control Panel</a>\
                             </section>",
                        );
                    }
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
                    st.hud = None;
                }
                if let Some(pid) = st.player_id {
                    if let Some(me) = lobby.players.iter().find(|p| p.id == pid) {
                        st.role = Some(me.role);
                    }
                }
                st.lobby = Some(lobby);
                st.error_banner = None;
                st.confirm_stop_engine = false;
            }
            ServerMessage::GameStarted {
                layout, hud_hint, ..
            } => {
                st.layout = layout;
                st.hud_hint = hud_hint;
                st.hud = None;
                st.outcome = None;
                st.error_banner = None;
                st.throttle_pointer_id = None;
                st.steer_pointer_id = None;
                st.racer_throttle = 0.0;
                st.racer_steer = 0.0;
                st.dirty_racer = false;
            }
            ServerMessage::GameHudUpdate(hud) => {
                st.hud = Some(hud);
                needs_full_render = false;
            }
            ServerMessage::MatchEnded(outcome) => {
                st.outcome = Some(outcome);
                st.touching = false;
                st.active_pointer_id = None;
                st.throttle_pointer_id = None;
                st.steer_pointer_id = None;
                st.racer_throttle = 0.0;
                st.racer_steer = 0.0;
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
        trigger_unlock_orientation();
        render_name_entry(&doc, &root, state);
        return;
    }

    match phase {
        LobbyPhase::Playing => match layout {
            TouchLayoutSpec::AirHockeyPad { side } => {
                render_air_hockey_pad(&doc, &root, state, side);
            }
            TouchLayoutSpec::TopDownRacerPad {
                car_color,
                time_trial,
            } => {
                trigger_landscape_lock();
                render_racer_pad(&doc, &root, state, car_color, time_trial);
            }
            _ => {
                trigger_unlock_orientation();
                render_lobby_view(&doc, &root, state);
            }
        },
        LobbyPhase::PostGame => {
            trigger_unlock_orientation();
            render_post_game(&doc, &root, state);
        }
        LobbyPhase::AwaitingHost | LobbyPhase::Lobby => {
            trigger_unlock_orientation();
            render_lobby_view(&doc, &root, state);
        }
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
    let (is_host, my_id, lobby) = {
        let st = state.borrow();
        (st.is_host(), st.player_id, st.lobby.clone())
    };
    let Some(lobby) = lobby else {
        render_static_message(doc, "Lobby", "Waiting for lobby state...");
        return;
    };

    let is_racer = lobby.selected_game == GameId::TopDownRacer;
    let card = doc.create_element("section").unwrap();
    card.set_class_name("card lobby-card");

    // Header
    let header = doc.create_element("div").unwrap();
    header.set_class_name("header-row");
    header.set_inner_html(&format!(
        "<h1 class=\"title-sm\">COUCHDECK</h1><span class=\"pill\">{}</span>",
        if is_host { "HOST" } else { "PLAYER" }
    ));
    let _ = card.append_child(&header);

    // Game selector for Host, or selected game title for guest players
    if is_host && lobby.available_games.len() > 1 {
        let picker = doc.create_element("div").unwrap();
        picker.set_class_name("game-picker");
        for game in &lobby.available_games {
            let btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
            let active = game.id == lobby.selected_game;
            btn.set_class_name(if active {
                "game-tab game-tab-active"
            } else {
                "game-tab"
            });
            btn.set_text_content(Some(&game.name));
            let state = Rc::clone(state);
            let gid = game.id;
            let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                state
                    .borrow()
                    .send(&ClientMessage::SelectGame { game_id: gid });
            });
            let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
            cb.forget();
            let _ = picker.append_child(&btn);
        }
        let _ = card.append_child(&picker);
    } else {
        let title = doc.create_element("h2").unwrap();
        title.set_class_name("section-title");
        title.set_text_content(Some(&format!(
            "Game: {}",
            lobby.selected_game.display_name()
        )));
        let _ = card.append_child(&title);
    }

    // Player list
    let ul = doc.create_element("ul").unwrap();
    ul.set_class_name("player-list");
    let mut players_html = String::new();
    for p in &lobby.players {
        let badge = if p.role == PlayerRole::Host {
            "HOST"
        } else {
            "PLAYER"
        };
        let swatch = if is_racer {
            format!(
                "<span class=\"player-swatch\" style=\"background:{};\"></span>",
                p.car_color.css_hex()
            )
        } else {
            String::new()
        };
        players_html.push_str(&format!(
            "<li class=\"player-row\"><span class=\"player-name-wrap\">{}<span>{}</span></span><span class=\"pill\">{}</span></li>",
            swatch,
            escape_html(&p.name),
            badge
        ));
    }
    ul.set_inner_html(&players_html);
    let _ = card.append_child(&ul);

    // Unique Car Color Picker (visible to ALL players when Top-Down Racer is selected)
    if is_racer {
        let color_sec = doc.create_element("div").unwrap();
        color_sec.set_class_name("color-section");
        let lbl = doc.create_element("div").unwrap();
        lbl.set_class_name("opt-label");
        lbl.set_text_content(Some("Your Car Color (Unique)"));
        let _ = color_sec.append_child(&lbl);

        let grid = doc.create_element("div").unwrap();
        grid.set_class_name("color-picker");
        for color in CarColor::ALL {
            let owner = lobby
                .players
                .iter()
                .find(|p| p.connected && p.car_color == color);
            let is_mine = owner.map(|p| Some(p.id) == my_id).unwrap_or(false);
            let taken_by_other = owner.is_some() && !is_mine;

            let btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
            let mut cls = String::from("color-swatch");
            if is_mine {
                cls.push_str(" swatch-mine");
            } else if taken_by_other {
                cls.push_str(" swatch-taken");
            }
            btn.set_class_name(&cls);
            btn.set_disabled(taken_by_other);
            let _ = btn.set_attribute("style", &format!("background:{};", color.css_hex()));
            let _ = btn.set_attribute("title", color.label());

            if is_mine {
                btn.set_text_content(Some("✓"));
            } else if let Some(other) = owner {
                let initial = other
                    .name
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_ascii_uppercase()
                    .to_string();
                btn.set_text_content(Some(&initial));
            }

            if !taken_by_other && !is_mine {
                let state = Rc::clone(state);
                let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                    state.borrow().send(&ClientMessage::SetCarColor { color });
                });
                let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
                cb.forget();
            }
            let _ = grid.append_child(&btn);
        }
        let _ = color_sec.append_child(&grid);
        let _ = card.append_child(&color_sec);
    }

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

                match (&spec.kind, current_val) {
                    (
                        GameOptionKind::IntRange {
                            min,
                            max,
                            step,
                            unit,
                            ..
                        },
                        GameOptionValue::Int(val),
                    ) => {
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
                            let _ = minus.add_event_listener_with_callback(
                                "click",
                                cb.as_ref().unchecked_ref(),
                            );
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
                            let _ = plus.add_event_listener_with_callback(
                                "click",
                                cb.as_ref().unchecked_ref(),
                            );
                            cb.forget();
                        }

                        let _ = ctrl.append_child(&minus);
                        let _ = ctrl.append_child(&readout);
                        let _ = ctrl.append_child(&plus);
                        let _ = row.append_child(&ctrl);
                        let _ = opts_box.append_child(&row);
                    }
                    (GameOptionKind::Choice { options, .. }, GameOptionValue::Choice(selected)) => {
                        if spec.key == "track_id" {
                            // Visual 3x3 Track Selector with live mini-track outlines
                            let sec = doc.create_element("div").unwrap();
                            sec.set_class_name("track-section");
                            let lbl = doc.create_element("div").unwrap();
                            lbl.set_class_name("opt-label");
                            lbl.set_text_content(Some("Select Track (9 Circuits)"));
                            let _ = sec.append_child(&lbl);

                            let grid = doc.create_element("div").unwrap();
                            grid.set_class_name("track-grid");

                            for (idx, name) in options.iter().enumerate() {
                                let tile: HtmlButtonElement =
                                    doc.create_element("button").unwrap().dyn_into().unwrap();
                                tile.set_class_name(if idx as u8 == selected {
                                    "track-tile track-tile-active"
                                } else {
                                    "track-tile"
                                });

                                let mini: HtmlCanvasElement =
                                    doc.create_element("canvas").unwrap().dyn_into().unwrap();
                                mini.set_class_name("track-canvas");
                                mini.set_width(116);
                                mini.set_height(66);
                                draw_mini_track_canvas(&mini, idx as u8);
                                let _ = tile.append_child(&mini);

                                let cap = doc.create_element("span").unwrap();
                                cap.set_class_name("track-tile-name");
                                cap.set_text_content(Some(name));
                                let _ = tile.append_child(&cap);

                                let state = Rc::clone(state);
                                let key = spec.key.clone();
                                let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                                    state.borrow().send(&ClientMessage::SetOption {
                                        key: key.clone(),
                                        value: GameOptionValue::Choice(idx as u8),
                                    });
                                });
                                let _ = tile.add_event_listener_with_callback(
                                    "click",
                                    cb.as_ref().unchecked_ref(),
                                );
                                cb.forget();
                                let _ = grid.append_child(&tile);
                            }

                            let _ = sec.append_child(&grid);
                            let _ = opts_box.append_child(&sec);
                        } else {
                            let row = doc.create_element("div").unwrap();
                            row.set_class_name("option-row");
                            let lbl = doc.create_element("div").unwrap();
                            lbl.set_class_name("opt-label");
                            lbl.set_text_content(Some(&spec.label));
                            let _ = row.append_child(&lbl);

                            let pills = doc.create_element("div").unwrap();
                            pills.set_class_name("choice-pills");
                            for (idx, opt_name) in options.iter().enumerate() {
                                let b: HtmlButtonElement =
                                    doc.create_element("button").unwrap().dyn_into().unwrap();
                                b.set_class_name(if idx as u8 == selected {
                                    "choice-pill choice-pill-active"
                                } else {
                                    "choice-pill"
                                });
                                b.set_text_content(Some(opt_name));
                                let state = Rc::clone(state);
                                let key = spec.key.clone();
                                let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                                    state.borrow().send(&ClientMessage::SetOption {
                                        key: key.clone(),
                                        value: GameOptionValue::Choice(idx as u8),
                                    });
                                });
                                let _ = b.add_event_listener_with_callback(
                                    "click",
                                    cb.as_ref().unchecked_ref(),
                                );
                                cb.forget();
                                let _ = pills.append_child(&b);
                            }
                            let _ = row.append_child(&pills);
                            let _ = opts_box.append_child(&row);
                        }
                    }
                    (GameOptionKind::Bool { .. }, GameOptionValue::Bool(val)) => {
                        let row = doc.create_element("div").unwrap();
                        row.set_class_name("option-row");
                        row.set_inner_html(&format!(
                            "<div class=\"opt-meta\"><div class=\"opt-label\">{}</div></div>",
                            escape_html(&spec.label)
                        ));
                        let toggle: HtmlButtonElement =
                            doc.create_element("button").unwrap().dyn_into().unwrap();
                        toggle.set_class_name("btn-step");
                        toggle.set_text_content(Some(if val { "ON" } else { "OFF" }));
                        let state = Rc::clone(state);
                        let key = spec.key.clone();
                        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                            state.borrow().send(&ClientMessage::SetOption {
                                key: key.clone(),
                                value: GameOptionValue::Bool(!val),
                            });
                        });
                        let _ = toggle
                            .add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
                        cb.forget();
                        let _ = row.append_child(&toggle);
                        let _ = opts_box.append_child(&row);
                    }
                    _ => {}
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

        // Start Match / Race / Time Trial button
        let start_btn: HtmlButtonElement =
            doc.create_element("button").unwrap().dyn_into().unwrap();
        start_btn.set_class_name("btn btn-primary");
        start_btn.set_disabled(!lobby.can_start);
        let ready_label = if is_racer {
            if lobby.players.len() <= 1 {
                "Start Time Trial"
            } else {
                "Start Race"
            }
        } else {
            "Start Match"
        };
        start_btn.set_text_content(Some(
            lobby.start_block_reason.as_deref().unwrap_or(ready_label),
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

        // Host "Turn Off Display (Sleep)" button with 2-tap safety confirmation
        append_host_sleep_button(doc, &card, state);
    } else {
        let note = doc.create_element("p").unwrap();
        note.set_class_name("hint");
        note.set_text_content(Some("Waiting for Host to configure and start the match..."));
        let _ = card.append_child(&note);
    }

    let _ = root.append_child(&card);
}

fn draw_mini_track_canvas(canvas: &HtmlCanvasElement, track_id: u8) {
    let Ok(Some(ctx_obj)) = canvas.get_context("2d") else {
        return;
    };
    let Ok(ctx) = ctx_obj.dyn_into::<CanvasRenderingContext2d>() else {
        return;
    };
    let w = canvas.width() as f64;
    let h = canvas.height() as f64;

    ctx.set_fill_style_str("#0d261a");
    ctx.fill_rect(0.0, 0.0, w, h);

    let track = build_track(track_id);
    if track.points.is_empty() {
        return;
    }
    let scale = ((w - 14.0) / (2.0 * TRACK_WORLD_HALF_W as f64))
        .min((h - 12.0) / (2.0 * TRACK_WORLD_HALF_H as f64));
    let cx = w * 0.5;
    let cy = h * 0.5;

    ctx.set_line_join("round");
    ctx.set_line_cap("round");
    ctx.begin_path();
    for (i, p) in track.points.iter().enumerate() {
        let px = cx + (p.x as f64) * scale;
        let py = cy + (p.y as f64) * scale;
        if i == 0 {
            ctx.move_to(px, py);
        } else {
            ctx.line_to(px, py);
        }
    }
    ctx.close_path();

    let road_w = ((track.road_half_width as f64) * 2.0 * scale).max(4.5);
    ctx.set_stroke_style_str("#dc2626");
    ctx.set_line_width(road_w + 2.5);
    ctx.stroke();

    ctx.set_stroke_style_str("#475569");
    ctx.set_line_width(road_w);
    ctx.stroke();

    // Start marker
    let sp = track.points[track.start_index];
    ctx.begin_path();
    let _ = ctx.arc(
        cx + (sp.x as f64) * scale,
        cy + (sp.y as f64) * scale,
        3.0,
        0.0,
        std::f64::consts::TAU,
    );
    ctx.set_fill_style_str("#facc15");
    ctx.fill();
}

// ---------------------------------------------------------------------------
// Air Hockey Touch Pad
// ---------------------------------------------------------------------------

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

    attach_air_hockey_pointer_handlers(&canvas, state);
    ensure_air_hockey_raf_loop(state, side);
    update_live_hud(state);
}

const TOUCH_SENSITIVITY_GAIN: f32 = 1.25;

fn apply_touch_sensitivity(raw_norm: f32) -> f32 {
    (0.5 + (raw_norm - 0.5) * TOUCH_SENSITIVITY_GAIN).clamp(0.0, 1.0)
}

fn attach_air_hockey_pointer_handlers(
    canvas: &HtmlCanvasElement,
    state: &Rc<RefCell<ControllerState>>,
) {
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

fn ensure_air_hockey_raf_loop(state: &Rc<RefCell<ControllerState>>, side: Side) {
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

    let margin = (1.0 - (1.0 / TOUCH_SENSITIVITY_GAIN as f64)) * 0.5;
    let gx = (w as f64) * margin;
    let gy = (h as f64) * margin;
    let gw = (w as f64) * (1.0 - 2.0 * margin);
    let gh = (h as f64) * (1.0 - 2.0 * margin);
    ctx.set_stroke_style_str("#1e293b");
    ctx.set_line_width(2.0);
    ctx.stroke_rect(gx, gy, gw, gh);

    let accent = match side {
        Side::Left => "#22d3ee",
        Side::Right => "#f43f5e",
    };
    ctx.set_fill_style_str(accent);
    match side {
        Side::Left => ctx.fill_rect(gx + gw - 5.0, gy, 5.0, gh),
        Side::Right => ctx.fill_rect(gx, gy, 5.0, gh),
    }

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

// ---------------------------------------------------------------------------
// Top-Down Racer Multi-Touch Landscape Controller
// Left ~34%: Fwd (up) / Rev (down) proportional speed pad (hold-to-drive)
// Right ~66%: <--- o ---> proportional steering pad
// ---------------------------------------------------------------------------

const RACER_SPLIT_RATIO: f64 = 0.34;
const THROTTLE_DEADZONE: f32 = 0.06;
const STEER_DEADZONE: f32 = 0.04;

fn render_racer_pad(
    doc: &Document,
    root: &Element,
    state: &Rc<RefCell<ControllerState>>,
    car_color: CarColor,
    time_trial: bool,
) {
    let wrap = doc.create_element("div").unwrap();
    wrap.set_class_name("pad-shell");

    let hud = doc.create_element("div").unwrap();
    hud.set_id("live-hud");
    hud.set_class_name("pad-hud racer-hud");
    let mode = if time_trial { "TIME TRIAL" } else { "RACE" };
    hud.set_inner_html(&format!(
        "<span class=\"player-swatch\" style=\"background:{};\"></span><span>{} — READY</span>",
        car_color.css_hex(),
        mode
    ));
    let _ = wrap.append_child(&hud);

    let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
    canvas.set_id("racer-pad");
    canvas.set_class_name("touch-pad");
    let _ = wrap.append_child(&canvas);
    let _ = root.append_child(&wrap);

    attach_racer_pointer_handlers(&canvas, state);
    ensure_racer_raf_loop(state, car_color);
    update_live_hud(state);
}

fn map_with_deadzone_and_gain(raw_signed: f32, deadzone: f32, gain: f32) -> f32 {
    let mag = raw_signed.abs();
    if mag <= deadzone {
        return 0.0;
    }
    let scaled = ((mag - deadzone) / (1.0 - deadzone)) * gain;
    raw_signed.signum() * scaled.clamp(0.0, 1.0)
}

fn compute_racer_throttle(canvas: &HtmlCanvasElement, client_y: f64) -> f32 {
    let rect = canvas.get_bounding_client_rect();
    let h = rect.height().max(1.0);
    let norm_y = ((client_y - rect.top()) / h) as f32;
    // Top = +1.0 (Fwd), center = 0.0, bottom = -1.0 (Rev)
    let raw = (0.5 - norm_y) * 2.0;
    map_with_deadzone_and_gain(raw, THROTTLE_DEADZONE, 1.18)
}

fn compute_racer_steer(canvas: &HtmlCanvasElement, client_x: f64) -> f32 {
    let rect = canvas.get_bounding_client_rect();
    let w = rect.width().max(1.0);
    let split_x = w * RACER_SPLIT_RATIO;
    let right_w = (w - split_x).max(1.0);
    let local_x = (client_x - rect.left() - split_x) / right_w;
    // Left = -1.0, center = 0.0, right = +1.0
    let raw = (local_x as f32 - 0.5) * 2.0;
    map_with_deadzone_and_gain(raw, STEER_DEADZONE, 1.22)
}

fn attach_racer_pointer_handlers(canvas: &HtmlCanvasElement, state: &Rc<RefCell<ControllerState>>) {
    // pointerdown: assign to left throttle zone or right steering zone independently
    {
        let state = Rc::clone(state);
        let c = canvas.clone();
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            ev.prevent_default();
            let _ = c.set_pointer_capture(ev.pointer_id());
            let rect = c.get_bounding_client_rect();
            let rel_x = ev.client_x() as f64 - rect.left();
            let is_left = rel_x < rect.width() * RACER_SPLIT_RATIO;

            let mut st = state.borrow_mut();
            if is_left {
                if st.throttle_pointer_id.is_none() {
                    st.throttle_pointer_id = Some(ev.pointer_id());
                    st.racer_throttle = compute_racer_throttle(&c, ev.client_y() as f64);
                    st.dirty_racer = true;
                    st.flush_racer_input();
                }
            } else if st.steer_pointer_id.is_none() {
                st.steer_pointer_id = Some(ev.pointer_id());
                st.racer_steer = compute_racer_steer(&c, ev.client_x() as f64);
                st.dirty_racer = true;
                st.flush_racer_input();
            }
        });
        let _ = canvas.add_event_listener_with_callback("pointerdown", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // pointermove: update whichever independent zone owns this pointer_id
    {
        let state = Rc::clone(state);
        let c = canvas.clone();
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            ev.prevent_default();
            let pid = ev.pointer_id();
            let mut st = state.borrow_mut();
            if st.throttle_pointer_id == Some(pid) {
                st.racer_throttle = compute_racer_throttle(&c, ev.client_y() as f64);
                st.dirty_racer = true;
            } else if st.steer_pointer_id == Some(pid) {
                st.racer_steer = compute_racer_steer(&c, ev.client_x() as f64);
                st.dirty_racer = true;
            }
        });
        let _ = canvas.add_event_listener_with_callback("pointermove", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // pointerup / pointercancel: spring-back to neutral (0.0) & flush immediately
    for evt_name in ["pointerup", "pointercancel"] {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            let pid = ev.pointer_id();
            let mut st = state.borrow_mut();
            if st.throttle_pointer_id == Some(pid) {
                st.throttle_pointer_id = None;
                st.racer_throttle = 0.0;
                st.dirty_racer = true;
                st.flush_racer_input();
            } else if st.steer_pointer_id == Some(pid) {
                st.steer_pointer_id = None;
                st.racer_steer = 0.0;
                st.dirty_racer = true;
                st.flush_racer_input();
            }
        });
        let _ = canvas.add_event_listener_with_callback(evt_name, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn ensure_racer_raf_loop(state: &Rc<RefCell<ControllerState>>, car_color: CarColor) {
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
            let is_racer = matches!(st.layout, TouchLayoutSpec::TopDownRacerPad { .. });
            if !is_racer {
                st.raf_running = false;
                false
            } else {
                if st.dirty_racer {
                    st.flush_racer_input();
                }
                draw_racer_pad(
                    st.racer_throttle,
                    st.racer_steer,
                    st.throttle_pointer_id.is_some(),
                    st.steer_pointer_id.is_some(),
                    car_color,
                );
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

fn draw_racer_pad(
    throttle: f32,
    steer: f32,
    throttle_active: bool,
    steer_active: bool,
    car_color: CarColor,
) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(el) = doc.get_element_by_id("racer-pad") else {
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

    let wf = w as f64;
    let hf = h as f64;
    let pad = 12.0;
    let gap = 12.0;
    let split_x = wf * RACER_SPLIT_RATIO;

    // Background
    ctx.set_fill_style_str("#0a0f1e");
    ctx.fill_rect(0.0, 0.0, wf, hf);

    // ---- LEFT ZONE: Speed (Fwd ↑ / Rev ↓) ----
    let lx = pad;
    let ly = pad;
    let lw = (split_x - pad - gap * 0.5).max(40.0);
    let lh = (hf - pad * 2.0).max(60.0);
    let l_cx = lx + lw * 0.5;
    let l_cy = ly + lh * 0.5;

    ctx.set_fill_style_str("#111930");
    ctx.fill_rect(lx, ly, lw, lh);
    ctx.set_stroke_style_str(if throttle_active {
        "#38bdf8"
    } else {
        "#263656"
    });
    ctx.set_line_width(3.0);
    ctx.stroke_rect(lx, ly, lw, lh);

    // Horizontal neutral divider
    ctx.set_stroke_style_str("#334155");
    ctx.set_line_width(2.0);
    ctx.begin_path();
    ctx.move_to(lx + 10.0, l_cy);
    ctx.line_to(lx + lw - 10.0, l_cy);
    ctx.stroke();

    // Vertical gauge track
    let track_half_h = (lh * 0.42).max(16.0);
    ctx.set_fill_style_str("#1e293b");
    ctx.fill_rect(l_cx - 10.0, l_cy - track_half_h, 20.0, track_half_h * 2.0);

    // Active speed fill from center
    if throttle.abs() > 0.01 {
        let fill_h = (throttle.abs() as f64) * track_half_h;
        ctx.set_fill_style_str(if throttle > 0.0 { "#22c55e" } else { "#f97316" });
        if throttle > 0.0 {
            ctx.fill_rect(l_cx - 10.0, l_cy - fill_h, 20.0, fill_h);
        } else {
            ctx.fill_rect(l_cx - 10.0, l_cy, 20.0, fill_h);
        }
    }

    // Labels & arrows (Fwd ↑ / Rev ↓)
    ctx.set_font("800 18px system-ui, sans-serif");
    ctx.set_text_align("center");
    ctx.set_fill_style_str("#4ade80");
    let _ = ctx.fill_text("FWD ▲", l_cx, ly + 28.0);
    ctx.set_fill_style_str("#fb923c");
    let _ = ctx.fill_text("REV ▼", l_cx, ly + lh - 14.0);

    // Throttle thumb handle
    let thumb_y = l_cy - (throttle as f64) * track_half_h;
    let thumb_r = if throttle_active { 26.0 } else { 20.0 };
    ctx.begin_path();
    let _ = ctx.arc(l_cx, thumb_y, thumb_r, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str(if throttle > 0.01 {
        "#22c55e"
    } else if throttle < -0.01 {
        "#f97316"
    } else {
        "#475569"
    });
    ctx.fill();
    ctx.begin_path();
    let _ = ctx.arc(l_cx, thumb_y, thumb_r * 0.42, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str("#f8fafc");
    ctx.fill();

    // ---- RIGHT ZONE: Steering (<--- o --->) ----
    let rx = split_x + gap * 0.5;
    let ry = pad;
    let rw = (wf - rx - pad).max(60.0);
    let rh = lh;
    let r_cx = rx + rw * 0.5;
    let r_cy = ry + rh * 0.5;

    ctx.set_fill_style_str("#111930");
    ctx.fill_rect(rx, ry, rw, rh);
    ctx.set_stroke_style_str(if steer_active {
        car_color.css_hex()
    } else {
        "#263656"
    });
    ctx.set_line_width(3.0);
    ctx.stroke_rect(rx, ry, rw, rh);

    // Horizontal steering rail
    let rail_half_w = (rw * 0.42).max(24.0);
    ctx.set_fill_style_str("#1e293b");
    ctx.fill_rect(r_cx - rail_half_w, r_cy - 10.0, rail_half_w * 2.0, 20.0);

    // Active steering fill from center o
    if steer.abs() > 0.01 {
        let fill_w = (steer.abs() as f64) * rail_half_w;
        ctx.set_fill_style_str(car_color.css_hex());
        if steer > 0.0 {
            ctx.fill_rect(r_cx, r_cy - 10.0, fill_w, 20.0);
        } else {
            ctx.fill_rect(r_cx - fill_w, r_cy - 10.0, fill_w, 20.0);
        }
    }

    // Center neutral ring "o" and directional arrows
    ctx.begin_path();
    let _ = ctx.arc(r_cx, r_cy, 12.0, 0.0, std::f64::consts::TAU);
    ctx.set_stroke_style_str("#94a3b8");
    ctx.set_line_width(3.0);
    ctx.stroke();

    ctx.set_font("800 20px system-ui, sans-serif");
    ctx.set_fill_style_str("#94a3b8");
    ctx.set_text_align("left");
    let _ = ctx.fill_text("◀ LEFT", rx + 18.0, ry + 32.0);
    ctx.set_text_align("right");
    let _ = ctx.fill_text("RIGHT ▶", rx + rw - 18.0, ry + 32.0);

    // Steering thumb handle
    let thumb_x = r_cx + (steer as f64) * rail_half_w;
    let s_thumb_r = if steer_active { 32.0 } else { 24.0 };
    ctx.begin_path();
    let _ = ctx.arc(thumb_x, r_cy, s_thumb_r, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str(if steer_active {
        car_color.css_hex()
    } else {
        "#475569"
    });
    ctx.fill();
    ctx.begin_path();
    let _ = ctx.arc(thumb_x, r_cy, s_thumb_r * 0.42, 0.0, std::f64::consts::TAU);
    ctx.set_fill_style_str("#f8fafc");
    ctx.fill();

    // Non-blocking landscape suggestion if held vertically
    if hf > wf {
        ctx.set_font("600 13px system-ui, sans-serif");
        ctx.set_text_align("center");
        ctx.set_fill_style_str("#fbbf24");
        let _ = ctx.fill_text(
            "Rotate phone sideways for best control",
            r_cx,
            ry + rh - 14.0,
        );
    }
}

fn format_race_time(secs: f32) -> String {
    let clamped = secs.max(0.0);
    let mins = (clamped / 60.0).floor() as u32;
    let rem = clamped - (mins as f32) * 60.0;
    format!("{:02}:{:05.2}", mins, rem)
}

fn update_live_hud(state: &Rc<RefCell<ControllerState>>) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(el) = doc.get_element_by_id("live-hud") else {
        return;
    };
    let st = state.borrow();
    match &st.hud {
        Some(GameHudSnapshot::AirHockey(hud)) => {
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
        Some(GameHudSnapshot::TopDownRacer(hud)) => {
            let me = st
                .player_id
                .and_then(|pid| hud.cars.iter().find(|c| c.player_id == pid));
            let swatch = me
                .map(|c| {
                    format!(
                        "<span class=\"player-swatch\" style=\"background:{};\"></span>",
                        c.color.css_hex()
                    )
                })
                .unwrap_or_default();

            let status = if hud.phase == RacePhase::Countdown {
                let n = hud.countdown_secs.ceil().clamp(1.0, 3.0) as u8;
                format!("{}  •  GET READY: {}", escape_html(&hud.track_name), n)
            } else if let Some(c) = me {
                let pos_str = if hud.time_trial {
                    "TIME TRIAL".to_string()
                } else {
                    format!("POS {}/{}", c.placement, hud.cars.len())
                };
                let best_str = c
                    .best_lap_secs
                    .map(|b| format!("  •  BEST {}", format_race_time(b)))
                    .unwrap_or_default();
                format!(
                    "{}  •  LAP {}/{}  •  {}{}",
                    pos_str,
                    c.lap,
                    hud.total_laps,
                    format_race_time(hud.race_elapsed_secs),
                    best_str
                )
            } else {
                format!(
                    "{}  •  {}",
                    escape_html(&hud.track_name),
                    format_race_time(hud.race_elapsed_secs)
                )
            };
            el.set_inner_html(&format!("{}<span>{}</span>", swatch, status));
        }
        None => {}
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
        let btn_state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            btn_state.borrow().send(&ClientMessage::ReturnToLobby);
        });
        let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
        let _ = card.append_child(&btn);

        // Allow Host to also turn off display directly from post-game screen
        append_host_sleep_button(doc, &card, state);
    } else {
        let p = doc.create_element("p").unwrap();
        p.set_class_name("hint");
        p.set_text_content(Some("Waiting for Host to return to lobby..."));
        let _ = card.append_child(&p);
    }

    let _ = root.append_child(&card);
}

fn append_host_sleep_button(doc: &Document, card: &Element, state: &Rc<RefCell<ControllerState>>) {
    let confirmed = state.borrow().confirm_stop_engine;
    let sleep_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    sleep_btn.set_class_name(if confirmed {
        "btn btn-danger"
    } else {
        "btn btn-sleep"
    });
    sleep_btn.set_text_content(Some(if confirmed {
        "Tap Again to Turn Off Display"
    } else {
        "Turn Off Display (Sleep)"
    }));

    let state = Rc::clone(state);
    let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
        let should_stop = {
            let mut st = state.borrow_mut();
            if st.confirm_stop_engine {
                st.confirm_stop_engine = false;
                st.send(&ClientMessage::StopEngine);
                true
            } else {
                st.confirm_stop_engine = true;
                false
            }
        };
        if !should_stop {
            render_app(&state);
        }
    });
    let _ = sleep_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
    cb.forget();
    let _ = card.append_child(&sleep_btn);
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

fn call_window_helper(name: &str) {
    if let Ok(win) = window() {
        if let Ok(func_val) = Reflect::get(&win, &JsValue::from_str(name)) {
            if let Ok(func) = func_val.dyn_into::<Function>() {
                let _ = func.call0(&win);
            }
        }
    }
}

fn trigger_immersive_mode() {
    call_window_helper("__couchdeckEnterImmersive");
}

fn trigger_landscape_lock() {
    call_window_helper("__couchdeckLockLandscape");
}

fn trigger_unlock_orientation() {
    call_window_helper("__couchdeckUnlockOrientation");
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

#[allow(dead_code)]
fn _touch_html_element(_el: &HtmlElement) {}
