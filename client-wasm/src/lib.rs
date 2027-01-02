use js_sys::{ArrayBuffer, Function, Reflect, Uint8Array};
use protocol::tracks::{build_track, TRACK_WORLD_HALF_H, TRACK_WORLD_HALF_W};
use protocol::{
    air_hockey_home_norm, apply_air_hockey_relative, decode, encode, map_air_hockey_absolute,
    AirHockeyControlMode, AirHockeyInput, BattleshipHudState, BattleshipInput, BattleshipPhase,
    CarColor, ClientMessage, DisplayCalibration, GameHudSnapshot, GameId, GameInput,
    GameOptionKind, GameOptionValue, LobbyPhase, LobbySnapshot, MatchOutcome, PlacedShip, PlayerId,
    PlayerRole, PublicCell, RacePhase, ServerMessage, ShipOrientation, Side, TopDownRacerInput,
    TouchLayoutSpec, AIR_HOCKEY_DEFAULT_SENSITIVITY, AIR_HOCKEY_MAX_SENSITIVITY,
    AIR_HOCKEY_MIN_SENSITIVITY, PROTOCOL_VERSION,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum BattleshipTab {
    EnemyRadar,
    MyFleet,
}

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
    info_banner: Option<String>,
    confirm_stop_engine: bool,
    abort_modal_open: bool,
    ah_settings_open: bool,
    // Per-player Air Hockey control preferences (persisted in localStorage)
    ah_mode: AirHockeyControlMode,
    ah_sensitivity: f32,
    ah_last_score: Option<(u8, u8)>,
    // Air Hockey touch state (coalesced & flushed on rAF)
    active_pointer_id: Option<i32>,
    touch_x: f32,
    touch_y: f32,
    ah_last_client_x: f64,
    ah_last_client_y: f64,
    ah_finger_x: f32,
    ah_finger_y: f32,
    touching: bool,
    dirty_touch: bool,
    // Top-Down Racer independent multi-touch state
    throttle_pointer_id: Option<i32>,
    steer_pointer_id: Option<i32>,
    racer_throttle: f32,
    racer_steer: f32,
    dirty_racer: bool,
    // Battleship mobile controller UI state
    bs_selected_ship: u8,
    bs_selected_was_unplaced: bool,
    bs_orientation: ShipOrientation,
    bs_tab: BattleshipTab,
    bs_last_phase: Option<BattleshipPhase>,
    bs_last_turn_mine: bool,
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

    fn reset_active_inputs(&mut self) {
        self.touching = false;
        self.active_pointer_id = None;
        self.dirty_touch = false;
        self.throttle_pointer_id = None;
        self.steer_pointer_id = None;
        if self.racer_throttle != 0.0 || self.racer_steer != 0.0 {
            self.racer_throttle = 0.0;
            self.racer_steer = 0.0;
            self.dirty_racer = true;
            self.flush_racer_input();
        }
        self.dirty_racer = false;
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

    let (ah_mode, ah_sensitivity) = load_air_hockey_prefs(&win);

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
        info_banner: None,
        confirm_stop_engine: false,
        abort_modal_open: false,
        ah_settings_open: false,
        ah_mode,
        ah_sensitivity,
        ah_last_score: None,
        active_pointer_id: None,
        touch_x: 0.5,
        touch_y: 0.5,
        ah_last_client_x: 0.0,
        ah_last_client_y: 0.0,
        ah_finger_x: 0.5,
        ah_finger_y: 0.5,
        touching: false,
        dirty_touch: false,
        throttle_pointer_id: None,
        steer_pointer_id: None,
        racer_throttle: 0.0,
        racer_steer: 0.0,
        dirty_racer: false,
        bs_selected_ship: 0,
        bs_selected_was_unplaced: true,
        bs_orientation: ShipOrientation::Horizontal,
        bs_tab: BattleshipTab::EnemyRadar,
        bs_last_phase: None,
        bs_last_turn_mine: false,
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
                if let TouchLayoutSpec::AirHockeyPad { side } = layout {
                    let (hx, hy) = air_hockey_home_norm(side);
                    st.touch_x = hx;
                    st.touch_y = hy;
                }
                st.ah_last_score = None;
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
                    st.abort_modal_open = false;
                    st.ah_settings_open = false;
                    st.touching = false;
                    st.active_pointer_id = None;
                    st.throttle_pointer_id = None;
                    st.steer_pointer_id = None;
                    st.racer_throttle = 0.0;
                    st.racer_steer = 0.0;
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
                if let TouchLayoutSpec::AirHockeyPad { side } = layout {
                    let (hx, hy) = air_hockey_home_norm(side);
                    st.touch_x = hx;
                    st.touch_y = hy;
                }
                st.ah_last_score = None;
                st.layout = layout;
                st.hud_hint = hud_hint;
                st.hud = None;
                st.outcome = None;
                st.error_banner = None;
                st.info_banner = None;
                st.abort_modal_open = false;
                st.ah_settings_open = false;
                st.ah_last_score = Some((0, 0));
                st.active_pointer_id = None;
                st.touching = false;
                st.dirty_touch = false;
                st.throttle_pointer_id = None;
                st.steer_pointer_id = None;
                st.racer_throttle = 0.0;
                st.racer_steer = 0.0;
                st.dirty_racer = false;
                st.bs_selected_ship = 0;
                st.bs_selected_was_unplaced = true;
                st.bs_orientation = ShipOrientation::Horizontal;
                st.bs_tab = BattleshipTab::EnemyRadar;
                st.bs_last_phase = None;
                st.bs_last_turn_mine = false;
            }
            ServerMessage::GameHudUpdate(hud) => {
                if let GameHudSnapshot::AirHockey(ref ah) = hud {
                    let new_score = (ah.score_left, ah.score_right);
                    if let Some(prev) = st.ah_last_score {
                        if new_score.0 > prev.0 || new_score.1 > prev.1 {
                            trigger_goal_vibrate();
                        }
                    }
                    st.ah_last_score = Some(new_score);
                }
                st.hud = Some(hud);
                needs_full_render = false;
            }
            ServerMessage::GameAborted { by_name } => {
                st.info_banner = Some(format!("Match aborted by {}.", by_name));
                st.outcome = None;
                st.abort_modal_open = false;
                st.ah_settings_open = false;
                st.touching = false;
                st.active_pointer_id = None;
                st.throttle_pointer_id = None;
                st.steer_pointer_id = None;
                st.racer_throttle = 0.0;
                st.racer_steer = 0.0;
                needs_full_render = false;
            }
            ServerMessage::MatchEnded(outcome) => {
                st.outcome = Some(outcome);
                st.abort_modal_open = false;
                st.ah_settings_open = false;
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

    let (needs_name, phase, calibrating, layout, error_banner, info_banner) = {
        let st = state.borrow();
        let phase = st
            .lobby
            .as_ref()
            .map(|l| l.phase)
            .unwrap_or(LobbyPhase::AwaitingHost);
        let calibrating = st.lobby.as_ref().map(|l| l.calibrating).unwrap_or(false);
        (
            st.needs_name,
            phase,
            calibrating,
            st.layout.clone(),
            st.error_banner.clone(),
            st.info_banner.clone(),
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

    if let Some(info) = info_banner {
        if phase != LobbyPhase::Playing && !calibrating {
            if let Ok(banner) = doc.create_element("div") {
                banner.set_class_name("info-banner");
                banner.set_text_content(Some(&info));
                let _ = root.append_child(&banner);
            }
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
            TouchLayoutSpec::BattleshipPad { seat, grid_size } => {
                trigger_unlock_orientation();
                render_battleship_pad(&doc, &root, state, seat, grid_size);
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
    let card = doc.create_element("section").unwrap();
    card.set_class_name("card");
    card.set_inner_html(
        "<h1 class=\"title\">COUCHDECK</h1>\
         <p class=\"badge\">Join CouchDeck Lobby</p>\
         <label class=\"label\" for=\"name-input\">Display Name</label>\
         <input id=\"name-input\" class=\"text-input\" maxlength=\"16\" placeholder=\"Enter your name\" autocomplete=\"nickname\" />\
         <button id=\"join-btn\" class=\"btn btn-primary\">Enter Lobby</button>",
    );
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
    let (my_id, lobby) = {
        let st = state.borrow();
        (st.player_id, st.lobby.clone())
    };
    let Some(lobby) = lobby else {
        render_static_message(doc, "Lobby", "Waiting for lobby state...");
        return;
    };

    if lobby.calibrating {
        render_calibration_card(doc, root, state, lobby.calibration);
        return;
    }

    let is_racer = lobby.selected_game == GameId::TopDownRacer;
    let is_air_hockey = lobby.selected_game == GameId::AirHockey;
    let card = doc.create_element("section").unwrap();
    card.set_class_name("card lobby-card");

    // Header
    let header = doc.create_element("div").unwrap();
    header.set_class_name("header-row");
    header
        .set_inner_html("<h1 class=\"title-sm\">COUCHDECK</h1><span class=\"pill\">CO-HOST</span>");
    let _ = card.append_child(&header);

    // Game selector (available to EVERY connected player)
    if lobby.available_games.len() > 1 {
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
                {
                    state.borrow_mut().info_banner = None;
                }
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
        let is_me = Some(p.id) == my_id;
        let badge = if is_me { "YOU" } else { "READY" };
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

    // Per-player Air Hockey Mallet Controls (saved in localStorage on this phone)
    if is_air_hockey {
        append_air_hockey_control_section(doc, &card, state, false);
    }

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

    // Pre-game configuration panel (accessible to EVERY connected player)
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
                        row.set_class_name("option-row option-row-stack");
                        row.set_inner_html(&format!(
                            "<div class=\"opt-meta\">\
                                   <div class=\"opt-label\">{}</div>\
                                   <div class=\"opt-desc\">{}</div>\
                                 </div>",
                            escape_html(&spec.label),
                            escape_html(&spec.description)
                        ));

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
                        "<div class=\"opt-meta\">\
                               <div class=\"opt-label\">{}</div>\
                               <div class=\"opt-desc\">{}</div>\
                             </div>",
                        escape_html(&spec.label),
                        escape_html(&spec.description)
                    ));
                    let toggle: HtmlButtonElement =
                        doc.create_element("button").unwrap().dyn_into().unwrap();
                    toggle.set_class_name(if val {
                        "btn-toggle btn-toggle-on"
                    } else {
                        "btn-toggle"
                    });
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
        "Hide Join QR on TV"
    } else {
        "Show Join QR on TV"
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

    // Calibrate TV Screen (overscan margins) button
    let cal_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    cal_btn.set_class_name("btn btn-secondary");
    let cal_label = if lobby.calibration.is_zero() {
        "Calibrate TV Screen Edges".to_string()
    } else {
        format!(
            "Calibrate TV Screen ({:.1}% / {:.1}%)",
            (lobby.calibration.left_tenths + lobby.calibration.right_tenths) as f32 / 20.0,
            (lobby.calibration.top_tenths + lobby.calibration.bottom_tenths) as f32 / 20.0
        )
    };
    cal_btn.set_text_content(Some(&cal_label));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            {
                state.borrow_mut().info_banner = None;
            }
            state
                .borrow()
                .send(&ClientMessage::SetCalibrationMode { active: true });
        });
        let _ = cal_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    let _ = card.append_child(&cal_btn);

    // Start Match / Race / Time Trial button
    let start_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    start_btn.set_class_name("btn btn-primary");
    start_btn.set_disabled(!lobby.can_start);
    let ready_label = if is_racer {
        if lobby.players.len() <= 1 {
            "Start Time Trial"
        } else {
            "Start Race"
        }
    } else if lobby.selected_game == GameId::Battleship && lobby.players.len() <= 1 {
        "Start vs. Admiral Bot"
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
        let _ = start_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    let _ = card.append_child(&start_btn);

    // "Turn Off Display (Sleep)" button with 2-tap safety confirmation
    append_host_sleep_button(doc, &card, state);

    let _ = root.append_child(&card);
}

fn render_calibration_card(
    doc: &Document,
    root: &Element,
    state: &Rc<RefCell<ControllerState>>,
    cal: DisplayCalibration,
) {
    let card = doc.create_element("section").unwrap();
    card.set_class_name("card lobby-card");

    let header = doc.create_element("div").unwrap();
    header.set_class_name("header-row");
    header.set_inner_html(
        "<h1 class=\"title-sm\">TV SCREEN CALIBRATION</h1><span class=\"pill\">LIVE</span>",
    );
    let _ = card.append_child(&header);

    let hint = doc.create_element("p").unwrap();
    hint.set_class_name("hint");
    hint.set_text_content(Some(
        "Watch the TV and increase margins until all 4 yellow edges & arrows are cleanly visible.",
    ));
    let _ = card.append_child(&hint);

    let grid = doc.create_element("div").unwrap();
    grid.set_class_name("cal-grid");

    let step: u16 = 5; // 0.5% per tap
    let max_t = DisplayCalibration::MAX_TENTHS;

    // Quick All-Edges stepper
    let all_avg = (cal.left_tenths + cal.right_tenths + cal.top_tenths + cal.bottom_tenths) / 4;
    append_cal_stepper_row(
        doc,
        &grid,
        "All Edges",
        "Shrink or expand all 4 sides together",
        all_avg,
        cal.is_zero(),
        cal.left_tenths >= max_t
            && cal.right_tenths >= max_t
            && cal.top_tenths >= max_t
            && cal.bottom_tenths >= max_t,
        {
            let state = Rc::clone(state);
            move || {
                let next = DisplayCalibration {
                    left_tenths: cal.left_tenths.saturating_sub(step),
                    right_tenths: cal.right_tenths.saturating_sub(step),
                    top_tenths: cal.top_tenths.saturating_sub(step),
                    bottom_tenths: cal.bottom_tenths.saturating_sub(step),
                }
                .clamped();
                state
                    .borrow()
                    .send(&ClientMessage::SetDisplayCalibration(next));
            }
        },
        {
            let state = Rc::clone(state);
            move || {
                let next = DisplayCalibration {
                    left_tenths: (cal.left_tenths + step).min(max_t),
                    right_tenths: (cal.right_tenths + step).min(max_t),
                    top_tenths: (cal.top_tenths + step).min(max_t),
                    bottom_tenths: (cal.bottom_tenths + step).min(max_t),
                }
                .clamped();
                state
                    .borrow()
                    .send(&ClientMessage::SetDisplayCalibration(next));
            }
        },
    );

    // Individual edges for fine tuning asymmetric TV overscan
    for (label, cur, make_next) in [
        (
            "Top Edge",
            cal.top_tenths,
            (Box::new(move |v: u16| DisplayCalibration {
                top_tenths: v,
                ..cal
            }) as Box<dyn Fn(u16) -> DisplayCalibration>),
        ),
        (
            "Bottom Edge",
            cal.bottom_tenths,
            Box::new(move |v: u16| DisplayCalibration {
                bottom_tenths: v,
                ..cal
            }),
        ),
        (
            "Left Edge",
            cal.left_tenths,
            Box::new(move |v: u16| DisplayCalibration {
                left_tenths: v,
                ..cal
            }),
        ),
        (
            "Right Edge",
            cal.right_tenths,
            Box::new(move |v: u16| DisplayCalibration {
                right_tenths: v,
                ..cal
            }),
        ),
    ] {
        let make_rc = Rc::new(make_next);
        let m1 = Rc::clone(&make_rc);
        let m2 = Rc::clone(&make_rc);
        let st1 = Rc::clone(state);
        let st2 = Rc::clone(state);
        append_cal_stepper_row(
            doc,
            &grid,
            label,
            "Fine-tune edge inset",
            cur,
            cur == 0,
            cur >= max_t,
            move || {
                let next = m1(cur.saturating_sub(step)).clamped();
                st1.borrow()
                    .send(&ClientMessage::SetDisplayCalibration(next));
            },
            move || {
                let next = m2((cur + step).min(max_t)).clamped();
                st2.borrow()
                    .send(&ClientMessage::SetDisplayCalibration(next));
            },
        );
    }

    let _ = card.append_child(&grid);

    let actions = doc.create_element("div").unwrap();
    actions.set_class_name("modal-actions");

    let reset_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    reset_btn.set_class_name("btn btn-secondary");
    reset_btn.set_text_content(Some("Reset (0%)"));
    reset_btn.set_disabled(cal.is_zero());
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state.borrow().send(&ClientMessage::SetDisplayCalibration(
                DisplayCalibration::default(),
            ));
        });
        let _ = reset_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let done_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    done_btn.set_class_name("btn btn-primary");
    done_btn.set_text_content(Some("Save & Done"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state
                .borrow()
                .send(&ClientMessage::SetCalibrationMode { active: false });
        });
        let _ = done_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = actions.append_child(&reset_btn);
    let _ = actions.append_child(&done_btn);
    let _ = card.append_child(&actions);
    let _ = root.append_child(&card);
}

#[allow(clippy::too_many_arguments)]
fn append_cal_stepper_row(
    doc: &Document,
    parent: &Element,
    label: &str,
    desc: &str,
    tenths: u16,
    minus_disabled: bool,
    plus_disabled: bool,
    mut on_minus: impl FnMut() + 'static,
    mut on_plus: impl FnMut() + 'static,
) {
    let row = doc.create_element("div").unwrap();
    row.set_class_name("option-row");
    row.set_inner_html(&format!(
        "<div class=\"opt-meta\">\
           <div class=\"opt-label\">{}</div>\
           <div class=\"opt-desc\">{}</div>\
         </div>",
        escape_html(label),
        escape_html(desc)
    ));

    let ctrl = doc.create_element("div").unwrap();
    ctrl.set_class_name("stepper");

    let minus: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    minus.set_class_name("btn-step");
    minus.set_text_content(Some("-"));
    minus.set_disabled(minus_disabled);
    {
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| on_minus());
        let _ = minus.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let readout = doc.create_element("span").unwrap();
    readout.set_class_name("step-val");
    readout.set_text_content(Some(&format!("{}.{}%", tenths / 10, tenths % 10)));

    let plus: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    plus.set_class_name("btn-step");
    plus.set_text_content(Some("+"));
    plus.set_disabled(plus_disabled);
    {
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| on_plus());
        let _ = plus.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = ctrl.append_child(&minus);
    let _ = ctrl.append_child(&readout);
    let _ = ctrl.append_child(&plus);
    let _ = row.append_child(&ctrl);
    let _ = parent.append_child(&row);
}

fn append_air_hockey_control_section(
    doc: &Document,
    parent: &Element,
    state: &Rc<RefCell<ControllerState>>,
    in_game_modal: bool,
) {
    let (mode, sens) = {
        let st = state.borrow();
        (st.ah_mode, st.ah_sensitivity)
    };
    let sec = doc.create_element("div").unwrap();
    sec.set_class_name("ctrl-section");

    let title = doc.create_element("div").unwrap();
    title.set_class_name("opt-label");
    title.set_text_content(Some("Your Mallet Controls (This Phone)"));
    let _ = sec.append_child(&title);

    let mode_desc = doc.create_element("div").unwrap();
    mode_desc.set_class_name("opt-desc");
    mode_desc.set_text_content(Some(match mode {
        AirHockeyControlMode::Absolute => {
            "Absolute: touching the pad moves your mallet directly to that spot."
        }
        AirHockeyControlMode::Relative => {
            "Relative: trackpad-style dragging — lift & reposition without jumping."
        }
    }));
    let _ = sec.append_child(&mode_desc);

    let pills = doc.create_element("div").unwrap();
    pills.set_class_name("mode-pills");
    for (m, label) in [
        (AirHockeyControlMode::Absolute, "Absolute"),
        (AirHockeyControlMode::Relative, "Relative"),
    ] {
        let btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
        btn.set_class_name(if m == mode {
            "choice-pill choice-pill-active"
        } else {
            "choice-pill"
        });
        btn.set_text_content(Some(label));
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let s_val = {
                let mut st = st_c.borrow_mut();
                st.ah_mode = m;
                st.ah_sensitivity
            };
            if let Ok(win) = window() {
                save_air_hockey_prefs(&win, m, s_val);
            }
            if in_game_modal {
                refresh_ah_settings_modal(&st_c);
            } else {
                render_app(&st_c);
            }
        });
        let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
        let _ = pills.append_child(&btn);
    }
    let _ = sec.append_child(&pills);

    // Sensitivity stepper (0.5x to 2.5x in 0.1x increments)
    let sens_row = doc.create_element("div").unwrap();
    sens_row.set_class_name("option-row");
    sens_row.set_inner_html(
        "<div class=\"opt-meta\">\
           <div class=\"opt-label\">Sensitivity</div>\
           <div class=\"opt-desc\">0.5× (precise) – 2.5× (fast flicks)</div>\
         </div>",
    );

    let ctrl = doc.create_element("div").unwrap();
    ctrl.set_class_name("stepper");

    let sens_tenths = (sens * 10.0).round() as i32;
    let min_tenths = (AIR_HOCKEY_MIN_SENSITIVITY * 10.0).round() as i32;
    let max_tenths = (AIR_HOCKEY_MAX_SENSITIVITY * 10.0).round() as i32;

    let minus: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    minus.set_class_name("btn-step");
    minus.set_text_content(Some("-"));
    minus.set_disabled(sens_tenths <= min_tenths);
    {
        let st_c = Rc::clone(state);
        let next_s = ((sens_tenths - 1).max(min_tenths) as f32) / 10.0;
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let cur_mode = {
                let mut st = st_c.borrow_mut();
                st.ah_sensitivity = next_s;
                st.ah_mode
            };
            if let Ok(win) = window() {
                save_air_hockey_prefs(&win, cur_mode, next_s);
            }
            if in_game_modal {
                refresh_ah_settings_modal(&st_c);
            } else {
                render_app(&st_c);
            }
        });
        let _ = minus.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let readout = doc.create_element("span").unwrap();
    readout.set_class_name("step-val");
    readout.set_text_content(Some(&format!("{:.1}×", sens)));

    let plus: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    plus.set_class_name("btn-step");
    plus.set_text_content(Some("+"));
    plus.set_disabled(sens_tenths >= max_tenths);
    {
        let st_c = Rc::clone(state);
        let next_s = ((sens_tenths + 1).min(max_tenths) as f32) / 10.0;
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let cur_mode = {
                let mut st = st_c.borrow_mut();
                st.ah_sensitivity = next_s;
                st.ah_mode
            };
            if let Ok(win) = window() {
                save_air_hockey_prefs(&win, cur_mode, next_s);
            }
            if in_game_modal {
                refresh_ah_settings_modal(&st_c);
            } else {
                render_app(&st_c);
            }
        });
        let _ = plus.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = ctrl.append_child(&minus);
    let _ = ctrl.append_child(&readout);
    let _ = ctrl.append_child(&plus);
    let _ = sens_row.append_child(&ctrl);
    let _ = sec.append_child(&sens_row);
    let _ = parent.append_child(&sec);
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
// Universal In-Game Abort Confirmation Modal
// ---------------------------------------------------------------------------

fn append_abort_modal(doc: &Document, container: &Element, state: &Rc<RefCell<ControllerState>>) {
    let backdrop = doc.create_element("div").unwrap();
    backdrop.set_id("abort-modal");
    backdrop.set_class_name("modal-backdrop modal-hidden");

    let card = doc.create_element("div").unwrap();
    card.set_class_name("modal-card");
    card.set_inner_html(
        "<h2 class=\"modal-title\">Abort Match?</h2>\
         <p class=\"hint\">Return everyone to the lobby and end the current game?</p>",
    );

    let actions = doc.create_element("div").unwrap();
    actions.set_class_name("modal-actions");

    let cancel_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    cancel_btn.set_class_name("btn btn-secondary");
    cancel_btn.set_text_content(Some("Keep Playing"));
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            set_abort_modal_open(&st_c, false);
        });
        let _ = cancel_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let confirm_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    confirm_btn.set_class_name("btn btn-danger");
    confirm_btn.set_text_content(Some("Abort to Lobby"));
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            set_abort_modal_open(&st_c, false);
            st_c.borrow().send(&ClientMessage::AbortGame);
        });
        let _ = confirm_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = actions.append_child(&cancel_btn);
    let _ = actions.append_child(&confirm_btn);
    let _ = card.append_child(&actions);
    let _ = backdrop.append_child(&card);
    let _ = container.append_child(&backdrop);
}

fn set_abort_modal_open(state: &Rc<RefCell<ControllerState>>, open: bool) {
    {
        let mut st = state.borrow_mut();
        st.abort_modal_open = open;
        if open {
            st.ah_settings_open = false;
            st.reset_active_inputs();
        }
    }
    if let Ok(win) = window() {
        if let Ok(doc) = document(&win) {
            if let Some(el) = doc.get_element_by_id("abort-modal") {
                el.set_class_name(if open {
                    "modal-backdrop"
                } else {
                    "modal-backdrop modal-hidden"
                });
            }
            if let Some(el) = doc.get_element_by_id("ah-settings-modal") {
                if open {
                    el.set_class_name("modal-backdrop modal-hidden");
                }
            }
        }
    }
}

fn make_abort_hud_button(
    doc: &Document,
    state: &Rc<RefCell<ControllerState>>,
) -> HtmlButtonElement {
    let btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    btn.set_class_name("hud-btn hud-btn-abort");
    let _ = btn.set_attribute("title", "Abort match");
    btn.set_text_content(Some("✕"));
    let st_c = Rc::clone(state);
    let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
        ev.stop_propagation();
        set_abort_modal_open(&st_c, true);
    });
    let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
    cb.forget();
    btn
}

fn set_ah_settings_modal_open(state: &Rc<RefCell<ControllerState>>, open: bool) {
    {
        let mut st = state.borrow_mut();
        st.ah_settings_open = open;
        if open {
            st.abort_modal_open = false;
            st.reset_active_inputs();
        }
    }
    if open {
        refresh_ah_settings_modal(state);
    }
    if let Ok(win) = window() {
        if let Ok(doc) = document(&win) {
            if let Some(el) = doc.get_element_by_id("ah-settings-modal") {
                el.set_class_name(if open {
                    "modal-backdrop"
                } else {
                    "modal-backdrop modal-hidden"
                });
            }
            if let Some(el) = doc.get_element_by_id("abort-modal") {
                if open {
                    el.set_class_name("modal-backdrop modal-hidden");
                }
            }
        }
    }
}

fn refresh_ah_settings_modal(state: &Rc<RefCell<ControllerState>>) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(body) = doc.get_element_by_id("ah-settings-body") else {
        return;
    };
    body.set_inner_html("");
    append_air_hockey_control_section(&doc, &body, state, true);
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
    hud.set_class_name("pad-hud pad-hud-bar");

    let gear_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    gear_btn.set_class_name("hud-btn");
    let _ = gear_btn.set_attribute("title", "Mallet controls");
    gear_btn.set_text_content(Some("⚙"));
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
            ev.stop_propagation();
            set_ah_settings_modal_open(&st_c, true);
        });
        let _ = gear_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let hud_text = doc.create_element("span").unwrap();
    hud_text.set_id("live-hud-text");
    hud_text.set_class_name("hud-center");
    hud_text.set_text_content(Some(side_name));

    let abort_btn = make_abort_hud_button(doc, state);

    let _ = hud.append_child(&gear_btn);
    let _ = hud.append_child(&hud_text);
    let _ = hud.append_child(&abort_btn);
    let _ = wrap.append_child(&hud);

    let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
    canvas.set_id("touch-pad");
    canvas.set_class_name(match side {
        Side::Left => "touch-pad side-left",
        Side::Right => "touch-pad side-right",
    });
    let _ = wrap.append_child(&canvas);

    // In-game Air Hockey settings overlay
    let settings_modal = doc.create_element("div").unwrap();
    settings_modal.set_id("ah-settings-modal");
    settings_modal.set_class_name("modal-backdrop modal-hidden");
    let s_card = doc.create_element("div").unwrap();
    s_card.set_class_name("modal-card");
    let s_title = doc.create_element("h2").unwrap();
    s_title.set_class_name("modal-title");
    s_title.set_text_content(Some("Air Hockey Controls"));
    let s_body = doc.create_element("div").unwrap();
    s_body.set_id("ah-settings-body");
    let done_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    done_btn.set_class_name("btn btn-primary");
    done_btn.set_text_content(Some("Done"));
    {
        let st_c = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            set_ah_settings_modal_open(&st_c, false);
        });
        let _ = done_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    let _ = s_card.append_child(&s_title);
    let _ = s_card.append_child(&s_body);
    let _ = s_card.append_child(&done_btn);
    let _ = settings_modal.append_child(&s_card);
    let _ = wrap.append_child(&settings_modal);

    append_abort_modal(doc, &wrap, state);
    let _ = root.append_child(&wrap);

    attach_air_hockey_pointer_handlers(&canvas, state);
    ensure_air_hockey_raf_loop(state);
    update_live_hud(state);
}

fn attach_air_hockey_pointer_handlers(
    canvas: &HtmlCanvasElement,
    state: &Rc<RefCell<ControllerState>>,
) {
    let apply_absolute =
        |canvas: &HtmlCanvasElement, st: &mut ControllerState, ev: &PointerEvent| {
            let rect = canvas.get_bounding_client_rect();
            let w = rect.width().max(1.0);
            let h = rect.height().max(1.0);
            let raw_x = ((ev.client_x() as f64 - rect.left()) / w) as f32;
            let raw_y = ((ev.client_y() as f64 - rect.top()) / h) as f32;
            st.touch_x = map_air_hockey_absolute(raw_x, st.ah_sensitivity);
            st.touch_y = map_air_hockey_absolute(raw_y, st.ah_sensitivity);
            st.ah_finger_x = raw_x.clamp(0.0, 1.0);
            st.ah_finger_y = raw_y.clamp(0.0, 1.0);
            st.touching = true;
            st.dirty_touch = true;
        };

    {
        let state = Rc::clone(state);
        let c = canvas.clone();
        let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
            ev.prevent_default();
            let mut st = state.borrow_mut();
            if st.abort_modal_open || st.ah_settings_open || st.active_pointer_id.is_some() {
                return;
            }
            let _ = c.set_pointer_capture(ev.pointer_id());
            st.active_pointer_id = Some(ev.pointer_id());

            match st.ah_mode {
                AirHockeyControlMode::Absolute => {
                    apply_absolute(&c, &mut st, &ev);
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
                }
                AirHockeyControlMode::Relative => {
                    // Anchor touch without jumping mallet position
                    let rect = c.get_bounding_client_rect();
                    let w = rect.width().max(1.0);
                    let h = rect.height().max(1.0);
                    st.ah_last_client_x = ev.client_x() as f64;
                    st.ah_last_client_y = ev.client_y() as f64;
                    st.ah_finger_x =
                        (((ev.client_x() as f64 - rect.left()) / w) as f32).clamp(0.0, 1.0);
                    st.ah_finger_y =
                        (((ev.client_y() as f64 - rect.top()) / h) as f32).clamp(0.0, 1.0);
                    st.touching = true;
                }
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
            if st.abort_modal_open || st.ah_settings_open {
                return;
            }
            if st.active_pointer_id != Some(ev.pointer_id()) {
                return;
            }
            match st.ah_mode {
                AirHockeyControlMode::Absolute => {
                    apply_absolute(&c, &mut st, &ev);
                }
                AirHockeyControlMode::Relative => {
                    let rect = c.get_bounding_client_rect();
                    let w = rect.width().max(1.0);
                    let h = rect.height().max(1.0);
                    let cx = ev.client_x() as f64;
                    let cy = ev.client_y() as f64;
                    let dx = (cx - st.ah_last_client_x) as f32;
                    let dy = (cy - st.ah_last_client_y) as f32;
                    st.ah_last_client_x = cx;
                    st.ah_last_client_y = cy;
                    st.ah_finger_x = (((cx - rect.left()) / w) as f32).clamp(0.0, 1.0);
                    st.ah_finger_y = (((cy - rect.top()) / h) as f32).clamp(0.0, 1.0);
                    let (nx, ny) = apply_air_hockey_relative(
                        (st.touch_x, st.touch_y),
                        dx,
                        dy,
                        w as f32,
                        h as f32,
                        st.ah_sensitivity,
                    );
                    st.touch_x = nx;
                    st.touch_y = ny;
                    st.touching = true;
                    st.dirty_touch = true;
                }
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
                // Flush any pending pointermove before clearing `touching`, so quick flicks
                // and Relative-mode clutches never lose their final delta on the server.
                if st.dirty_touch {
                    st.input_seq = st.input_seq.wrapping_add(1);
                    let input = AirHockeyInput {
                        seq: st.input_seq,
                        x: st.touch_x,
                        y: st.touch_y,
                        touching: true,
                    };
                    st.send(&ClientMessage::GameInput(GameInput::AirHockey(input)));
                }
                st.active_pointer_id = None;
                st.touching = false;
                st.dirty_touch = true;
            }
        });
        let _ = canvas.add_event_listener_with_callback(evt_name, cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

fn ensure_air_hockey_raf_loop(state: &Rc<RefCell<ControllerState>>) {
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
            let TouchLayoutSpec::AirHockeyPad { side } = st.layout else {
                st.raf_running = false;
                return;
            };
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
            draw_touch_pad(
                st.touch_x,
                st.touch_y,
                st.touching,
                side,
                st.ah_mode,
                st.ah_sensitivity,
                st.ah_finger_x,
                st.ah_finger_y,
            );
            true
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

#[allow(clippy::too_many_arguments)]
fn draw_touch_pad(
    nx: f32,
    ny: f32,
    touching: bool,
    side: Side,
    mode: AirHockeyControlMode,
    sensitivity: f32,
    finger_x: f32,
    finger_y: f32,
) {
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

    let wf = w as f64;
    let hf = h as f64;
    ctx.set_fill_style_str("#0b1224");
    ctx.fill_rect(0.0, 0.0, wf, hf);

    let accent = match side {
        Side::Left => "#22d3ee",
        Side::Right => "#f43f5e",
    };

    match mode {
        AirHockeyControlMode::Absolute => {
            let gain = sensitivity.max(1.0) as f64;
            let margin = ((1.0 - (1.0 / gain)) * 0.5).clamp(0.0, 0.36);
            let gx = wf * margin;
            let gy = hf * margin;
            let gw = wf * (1.0 - 2.0 * margin);
            let gh = hf * (1.0 - 2.0 * margin);
            ctx.set_stroke_style_str("#1e293b");
            ctx.set_line_width(2.0);
            ctx.stroke_rect(gx, gy, gw, gh);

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

            ctx.set_font("700 12px system-ui, sans-serif");
            ctx.set_text_align("center");
            ctx.set_fill_style_str("#475569");
            let _ = ctx.fill_text(
                &format!("ABSOLUTE • {:.1}×", sensitivity),
                wf * 0.5,
                hf - 14.0,
            );
        }
        AirHockeyControlMode::Relative => {
            // Dotted trackpad texture
            ctx.set_fill_style_str("#1e293b");
            let step = 32.0;
            let mut y = step;
            while y < hf - 16.0 {
                let mut x = step;
                while x < wf - 16.0 {
                    ctx.fill_rect(x - 1.0, y - 1.0, 2.0, 2.0);
                    x += step;
                }
                y += step;
            }

            // Rink-half boundary frame showing live mallet location
            let pad = 18.0;
            let gx = pad;
            let gy = pad;
            let gw = (wf - pad * 2.0).max(20.0);
            let gh = (hf - pad * 2.0).max(20.0);
            ctx.set_stroke_style_str("#1e3a5f");
            ctx.set_line_width(2.0);
            ctx.stroke_rect(gx, gy, gw, gh);

            ctx.set_fill_style_str(accent);
            match side {
                Side::Left => ctx.fill_rect(gx + gw - 5.0, gy, 5.0, gh),
                Side::Right => ctx.fill_rect(gx, gy, 5.0, gh),
            }

            // Subtle finger halo while dragging
            if touching {
                let fx = (finger_x as f64) * wf;
                let fy = (finger_y as f64) * hf;
                ctx.begin_path();
                let _ = ctx.arc(fx, fy, 34.0, 0.0, std::f64::consts::TAU);
                ctx.set_stroke_style_str("rgba(148, 163, 184, 0.45)");
                ctx.set_line_width(2.5);
                ctx.stroke();
            }

            // Live mallet position indicator inside the rink half
            let px = gx + (nx as f64) * gw;
            let py = gy + (ny as f64) * gh;
            let r = if touching { 34.0 } else { 28.0 };
            ctx.begin_path();
            let _ = ctx.arc(px, py, r, 0.0, std::f64::consts::TAU);
            ctx.set_fill_style_str(if touching { accent } else { "#334155" });
            ctx.fill();
            ctx.begin_path();
            let _ = ctx.arc(px, py, r * 0.45, 0.0, std::f64::consts::TAU);
            ctx.set_fill_style_str("#f8fafc");
            ctx.fill();

            ctx.set_font("700 12px system-ui, sans-serif");
            ctx.set_text_align("center");
            ctx.set_fill_style_str("#64748b");
            let _ = ctx.fill_text(
                &format!("TRACKPAD (RELATIVE) • {:.1}×", sensitivity),
                wf * 0.5,
                hf - 14.0,
            );
        }
    }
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
    hud.set_class_name("pad-hud racer-hud pad-hud-bar");

    let spacer = doc.create_element("span").unwrap();
    spacer.set_class_name("hud-spacer");

    let hud_text = doc.create_element("span").unwrap();
    hud_text.set_id("live-hud-text");
    hud_text.set_class_name("hud-center");
    let mode = if time_trial { "TIME TRIAL" } else { "RACE" };
    hud_text.set_inner_html(&format!(
        "<span class=\"player-swatch\" style=\"background:{};\"></span><span>{} — READY</span>",
        car_color.css_hex(),
        mode
    ));

    let abort_btn = make_abort_hud_button(doc, state);
    let _ = hud.append_child(&spacer);
    let _ = hud.append_child(&hud_text);
    let _ = hud.append_child(&abort_btn);
    let _ = wrap.append_child(&hud);

    let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
    canvas.set_id("racer-pad");
    canvas.set_class_name("touch-pad");
    let _ = wrap.append_child(&canvas);
    append_abort_modal(doc, &wrap, state);
    let _ = root.append_child(&wrap);

    attach_racer_pointer_handlers(&canvas, state);
    ensure_racer_raf_loop(state);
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
            let mut st = state.borrow_mut();
            if st.abort_modal_open {
                return;
            }
            let _ = c.set_pointer_capture(ev.pointer_id());
            let rect = c.get_bounding_client_rect();
            let rel_x = ev.client_x() as f64 - rect.left();
            let is_left = rel_x < rect.width() * RACER_SPLIT_RATIO;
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

fn ensure_racer_raf_loop(state: &Rc<RefCell<ControllerState>>) {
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
            let TouchLayoutSpec::TopDownRacerPad { car_color, .. } = st.layout else {
                st.raf_running = false;
                return;
            };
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

// ---------------------------------------------------------------------------
// Battleship ('Schiffe versenken') Portrait Mobile Controller
// ---------------------------------------------------------------------------

const BS_LABEL_MARGIN: f64 = 22.0;

fn bs_format_coord(col: u8, row: u8) -> String {
    let letter = (b'A' + col.min(9)) as char;
    format!("{}{}", letter, row + 1)
}

fn bs_ship_contains(ship: PlacedShip, col: u8, row: u8) -> bool {
    match ship.orientation {
        ShipOrientation::Horizontal => {
            row == ship.row && col >= ship.col && col < ship.col + ship.length
        }
        ShipOrientation::Vertical => {
            col == ship.col && row >= ship.row && row < ship.row + ship.length
        }
    }
}

fn render_battleship_pad(
    doc: &Document,
    root: &Element,
    state: &Rc<RefCell<ControllerState>>,
    _seat: u8,
    _grid_size: u8,
) {
    let shell = doc.create_element("div").unwrap();
    shell.set_class_name("bs-shell");

    // Top HUD status bar
    let hud = doc.create_element("div").unwrap();
    hud.set_id("live-hud");
    hud.set_class_name("bs-hud bs-hud-deploy");
    let hud_text = doc.create_element("span").unwrap();
    hud_text.set_id("live-hud-text");
    hud_text.set_class_name("bs-hud-inner");
    hud_text.set_text_content(Some("Loading Battleship..."));
    let abort_btn = make_abort_hud_button(doc, state);
    let _ = hud.append_child(&hud_text);
    let _ = hud.append_child(&abort_btn);
    let _ = shell.append_child(&hud);

    // Inline feedback notice (invalid placement etc.)
    let notice = doc.create_element("div").unwrap();
    notice.set_id("bs-notice");
    notice.set_class_name("bs-notice bs-hidden");
    let _ = shell.append_child(&notice);

    // Battle mode tab switcher (Enemy Radar vs My Fleet)
    let tabs = doc.create_element("div").unwrap();
    tabs.set_id("bs-tabs");
    tabs.set_class_name("bs-tabs bs-hidden");

    let enemy_tab: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    enemy_tab.set_id("bs-tab-enemy");
    enemy_tab.set_class_name("bs-tab bs-tab-active");
    enemy_tab.set_text_content(Some("Enemy Radar"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state.borrow_mut().bs_tab = BattleshipTab::EnemyRadar;
            update_live_hud(&state);
        });
        let _ = enemy_tab.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let mine_tab: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    mine_tab.set_id("bs-tab-mine");
    mine_tab.set_class_name("bs-tab");
    mine_tab.set_text_content(Some("My Fleet"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state.borrow_mut().bs_tab = BattleshipTab::MyFleet;
            update_live_hud(&state);
        });
        let _ = mine_tab.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = tabs.append_child(&enemy_tab);
    let _ = tabs.append_child(&mine_tab);
    let _ = shell.append_child(&tabs);

    // Interactive 10x10 Grid Canvas
    let board_wrap = doc.create_element("div").unwrap();
    board_wrap.set_class_name("bs-board-wrap");
    let canvas: HtmlCanvasElement = doc.create_element("canvas").unwrap().dyn_into().unwrap();
    canvas.set_id("bs-board");
    canvas.set_class_name("bs-board");
    let _ = board_wrap.append_child(&canvas);
    let _ = shell.append_child(&board_wrap);

    // Placement Panel (Ship tray + Rotate/Random/Clear + Ready button)
    let place_panel = doc.create_element("div").unwrap();
    place_panel.set_id("bs-placement-panel");
    place_panel.set_class_name("bs-panel");

    let tray = doc.create_element("div").unwrap();
    tray.set_id("bs-ship-tray");
    tray.set_class_name("bs-ship-tray");
    let _ = place_panel.append_child(&tray);

    let act_row = doc.create_element("div").unwrap();
    act_row.set_class_name("bs-actions-row");

    let rot_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    rot_btn.set_id("bs-rotate-btn");
    rot_btn.set_class_name("bs-act-btn");
    rot_btn.set_text_content(Some("Rotate: Horiz →"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let maybe_inplace = {
                let mut st = state.borrow_mut();
                st.bs_orientation = match st.bs_orientation {
                    ShipOrientation::Horizontal => ShipOrientation::Vertical,
                    ShipOrientation::Vertical => ShipOrientation::Horizontal,
                };
                let new_orient = st.bs_orientation;
                let sel = st.bs_selected_ship as usize;
                if let Some(GameHudSnapshot::Battleship(hud)) = &st.hud {
                    if hud.phase == BattleshipPhase::Placement && !hud.my_ready {
                        hud.my_ships.get(sel).and_then(|s| *s).map(|ship| {
                            BattleshipInput::PlaceShip {
                                ship_index: ship.id,
                                col: ship.col,
                                row: ship.row,
                                orientation: new_orient,
                            }
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(inp) = maybe_inplace {
                state
                    .borrow()
                    .send(&ClientMessage::GameInput(GameInput::Battleship(inp)));
            }
            update_live_hud(&state);
        });
        let _ = rot_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let rand_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    rand_btn.set_id("bs-random-btn");
    rand_btn.set_class_name("bs-act-btn");
    rand_btn.set_text_content(Some("Random"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            state
                .borrow()
                .send(&ClientMessage::GameInput(GameInput::Battleship(
                    BattleshipInput::AutoPlace,
                )));
        });
        let _ = rand_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let clear_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    clear_btn.set_id("bs-clear-btn");
    clear_btn.set_class_name("bs-act-btn");
    clear_btn.set_text_content(Some("Clear"));
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            {
                let mut st = state.borrow_mut();
                st.bs_selected_ship = 0;
                st.bs_selected_was_unplaced = true;
            }
            state
                .borrow()
                .send(&ClientMessage::GameInput(GameInput::Battleship(
                    BattleshipInput::ClearFleet,
                )));
        });
        let _ = clear_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    let _ = act_row.append_child(&rot_btn);
    let _ = act_row.append_child(&rand_btn);
    let _ = act_row.append_child(&clear_btn);
    let _ = place_panel.append_child(&act_row);

    let ready_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    ready_btn.set_id("bs-ready-btn");
    ready_btn.set_class_name("btn btn-primary bs-cta");
    ready_btn.set_text_content(Some("READY FOR BATTLE"));
    ready_btn.set_disabled(true);
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let is_ready = matches!(
                &state.borrow().hud,
                Some(GameHudSnapshot::Battleship(h)) if h.my_ready
            );
            let inp = if is_ready {
                BattleshipInput::CancelReady
            } else {
                BattleshipInput::ConfirmReady
            };
            state
                .borrow()
                .send(&ClientMessage::GameInput(GameInput::Battleship(inp)));
        });
        let _ = ready_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    let _ = place_panel.append_child(&ready_btn);
    let _ = shell.append_child(&place_panel);

    // Battle Panel (Big FIRE CTA)
    let battle_panel = doc.create_element("div").unwrap();
    battle_panel.set_id("bs-battle-panel");
    battle_panel.set_class_name("bs-panel bs-hidden");

    let fire_btn: HtmlButtonElement = doc.create_element("button").unwrap().dyn_into().unwrap();
    fire_btn.set_id("bs-fire-btn");
    fire_btn.set_class_name("btn bs-btn-fire");
    fire_btn.set_text_content(Some("TAP ENEMY RADAR TO AIM"));
    fire_btn.set_disabled(true);
    {
        let state = Rc::clone(state);
        let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
            let fire_target = {
                let st = state.borrow();
                if let Some(GameHudSnapshot::Battleship(h)) = &st.hud {
                    if h.phase == BattleshipPhase::Battle && h.is_my_turn {
                        h.aim_cell
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((col, row)) = fire_target {
                state
                    .borrow()
                    .send(&ClientMessage::GameInput(GameInput::Battleship(
                        BattleshipInput::Fire { col, row },
                    )));
            }
        });
        let _ = fire_btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    let _ = battle_panel.append_child(&fire_btn);
    let _ = shell.append_child(&battle_panel);
    append_abort_modal(doc, &shell, state);

    let _ = root.append_child(&shell);

    attach_battleship_board_handler(&canvas, state);
    update_live_hud(state);
}

fn attach_battleship_board_handler(
    canvas: &HtmlCanvasElement,
    state: &Rc<RefCell<ControllerState>>,
) {
    let c = canvas.clone();
    let state = Rc::clone(state);
    let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
        ev.prevent_default();
        let rect = c.get_bounding_client_rect();
        let side = rect.width().min(rect.height()).max(1.0);
        let grid_px = (side - BS_LABEL_MARGIN - 4.0).max(1.0);
        let rx = (ev.client_x() as f64) - rect.left() - BS_LABEL_MARGIN;
        let ry = (ev.client_y() as f64) - rect.top() - BS_LABEL_MARGIN;
        if rx < 0.0 || ry < 0.0 || rx >= grid_px || ry >= grid_px {
            return;
        }

        let mut action: Option<BattleshipInput> = None;
        let mut redraw_local = false;

        {
            let mut st = state.borrow_mut();
            let Some(GameHudSnapshot::Battleship(hud)) = st.hud.clone() else {
                return;
            };
            let n = hud.grid_size.max(1) as f64;
            let col = ((rx / grid_px) * n).floor().clamp(0.0, n - 1.0) as u8;
            let row = ((ry / grid_px) * n).floor().clamp(0.0, n - 1.0) as u8;

            match hud.phase {
                BattleshipPhase::Placement => {
                    if hud.my_ready {
                        return;
                    }
                    let sel = st.bs_selected_ship as usize;
                    let sel_is_placed = hud.my_ships.get(sel).and_then(|s| *s).is_some();

                    // If tapping a placed ship while our current ship is already placed, select that ship
                    if sel_is_placed {
                        if let Some((idx, tapped)) =
                            hud.my_ships.iter().enumerate().find_map(|(i, s)| {
                                s.filter(|sh| bs_ship_contains(*sh, col, row))
                                    .map(|sh| (i, sh))
                            })
                        {
                            if idx != sel {
                                st.bs_selected_ship = idx as u8;
                                st.bs_selected_was_unplaced = false;
                                st.bs_orientation = tapped.orientation;
                                redraw_local = true;
                            } else {
                                // Tapping currently selected placed ship again rotates it in place
                                let next_orient = match tapped.orientation {
                                    ShipOrientation::Horizontal => ShipOrientation::Vertical,
                                    ShipOrientation::Vertical => ShipOrientation::Horizontal,
                                };
                                st.bs_orientation = next_orient;
                                action = Some(BattleshipInput::PlaceShip {
                                    ship_index: tapped.id,
                                    col: tapped.col,
                                    row: tapped.row,
                                    orientation: next_orient,
                                });
                            }
                        } else {
                            action = Some(BattleshipInput::PlaceShip {
                                ship_index: st.bs_selected_ship,
                                col,
                                row,
                                orientation: st.bs_orientation,
                            });
                        }
                    } else {
                        st.bs_selected_was_unplaced = true;
                        action = Some(BattleshipInput::PlaceShip {
                            ship_index: st.bs_selected_ship,
                            col,
                            row,
                            orientation: st.bs_orientation,
                        });
                    }
                }
                BattleshipPhase::Battle
                    if st.bs_tab == BattleshipTab::EnemyRadar && hud.is_my_turn =>
                {
                    let idx = (row as usize) * (hud.grid_size as usize) + (col as usize);
                    if hud.enemy_board.get(idx).copied() == Some(PublicCell::Unknown) {
                        action = Some(BattleshipInput::AimCell { col, row });
                    }
                }
                _ => {}
            }
        }

        if let Some(inp) = action {
            state
                .borrow()
                .send(&ClientMessage::GameInput(GameInput::Battleship(inp)));
        } else if redraw_local {
            update_live_hud(&state);
        }
    });
    let _ = canvas.add_event_listener_with_callback("pointerdown", cb.as_ref().unchecked_ref());
    cb.forget();
}

fn update_battleship_ui(doc: &Document, state: &Rc<RefCell<ControllerState>>) {
    let (hud, selected_ship, orientation, tab) = {
        let mut st = state.borrow_mut();
        let Some(GameHudSnapshot::Battleship(hud)) = st.hud.clone() else {
            return;
        };

        // Auto-switch to Enemy Radar when entering Battle or when turn becomes ours
        if st.bs_last_phase != Some(hud.phase) {
            if hud.phase == BattleshipPhase::Battle {
                st.bs_tab = BattleshipTab::EnemyRadar;
            }
            st.bs_last_phase = Some(hud.phase);
        }
        if hud.is_my_turn && !st.bs_last_turn_mine {
            st.bs_tab = BattleshipTab::EnemyRadar;
        }
        st.bs_last_turn_mine = hud.is_my_turn;

        // Auto-advance selected ship to the next unplaced ship after placing one
        if hud.phase == BattleshipPhase::Placement {
            let sel = st.bs_selected_ship as usize;
            if sel >= hud.fleet_spec.len() {
                st.bs_selected_ship = 0;
            }
            let curr_placed = hud
                .my_ships
                .get(st.bs_selected_ship as usize)
                .and_then(|s| *s)
                .is_some();
            if st.bs_selected_was_unplaced && curr_placed {
                if let Some(next_unplaced) = hud.my_ships.iter().position(|s| s.is_none()) {
                    st.bs_selected_ship = next_unplaced as u8;
                    st.bs_selected_was_unplaced = true;
                } else {
                    st.bs_selected_was_unplaced = false;
                }
            }
        }

        (hud, st.bs_selected_ship, st.bs_orientation, st.bs_tab)
    };

    // 1. Update top HUD bar (preserving the abort button!)
    if let Some(el) = doc.get_element_by_id("live-hud") {
        let hud_cls = match hud.phase {
            BattleshipPhase::Placement => {
                if hud.my_ready {
                    "bs-hud bs-hud-ready"
                } else {
                    "bs-hud bs-hud-deploy"
                }
            }
            BattleshipPhase::Battle if hud.is_my_turn => "bs-hud bs-hud-your-turn",
            BattleshipPhase::ShotResolve => "bs-hud bs-hud-action",
            BattleshipPhase::Finished => "bs-hud bs-hud-ready",
            _ => "bs-hud bs-hud-wait",
        };
        el.set_class_name(hud_cls);
    }
    if let Some(el) = doc.get_element_by_id("live-hud-text") {
        el.set_inner_html(&format!(
            "<span class=\"bs-hud-msg\">{}</span>\
             <span class=\"bs-hud-counts\">You: {} &bull; Enemy: {}</span>",
            escape_html(&hud.status_text),
            hud.my_ships_remaining,
            hud.enemy_ships_remaining
        ));
    }

    // 2. Update feedback notice
    if let Some(notice) = doc.get_element_by_id("bs-notice") {
        if let Some(msg) = &hud.feedback_notice {
            notice.set_class_name("bs-notice");
            notice.set_text_content(Some(msg));
        } else {
            notice.set_class_name("bs-notice bs-hidden");
            notice.set_text_content(Some(""));
        }
    }

    // 3. Toggle Placement vs Battle panels & tabs
    let in_placement = hud.phase == BattleshipPhase::Placement;
    if let Some(tabs) = doc.get_element_by_id("bs-tabs") {
        tabs.set_class_name(if in_placement {
            "bs-tabs bs-hidden"
        } else {
            "bs-tabs"
        });
    }
    if let Some(et) = doc.get_element_by_id("bs-tab-enemy") {
        et.set_class_name(if tab == BattleshipTab::EnemyRadar {
            "bs-tab bs-tab-active"
        } else {
            "bs-tab"
        });
    }
    if let Some(mt) = doc.get_element_by_id("bs-tab-mine") {
        mt.set_class_name(if tab == BattleshipTab::MyFleet {
            "bs-tab bs-tab-active"
        } else {
            "bs-tab"
        });
    }
    if let Some(pp) = doc.get_element_by_id("bs-placement-panel") {
        pp.set_class_name(if in_placement {
            "bs-panel"
        } else {
            "bs-panel bs-hidden"
        });
    }
    if let Some(bp) = doc.get_element_by_id("bs-battle-panel") {
        bp.set_class_name(if in_placement {
            "bs-panel bs-hidden"
        } else {
            "bs-panel"
        });
    }

    // 4. Update placement tray & buttons
    if in_placement {
        if let Some(tray) = doc.get_element_by_id("bs-ship-tray") {
            tray.set_inner_html("");
            for (idx, &len) in hud.fleet_spec.iter().enumerate() {
                let placed = hud.my_ships.get(idx).and_then(|s| *s);
                let btn: HtmlButtonElement =
                    doc.create_element("button").unwrap().dyn_into().unwrap();
                let mut cls = String::from("bs-ship-chip");
                if idx as u8 == selected_ship {
                    cls.push_str(" bs-ship-chip-selected");
                }
                if placed.is_some() {
                    cls.push_str(" bs-ship-chip-placed");
                }
                btn.set_class_name(&cls);
                btn.set_disabled(hud.my_ready);
                let check = if placed.is_some() { "✓" } else { "" };
                btn.set_text_content(Some(&format!("{}{}", len, check)));

                let state_c = Rc::clone(state);
                let orient_existing = placed.map(|s| s.orientation);
                let is_unplaced = placed.is_none();
                let cb = Closure::<dyn FnMut(Event)>::new(move |_| {
                    {
                        let mut st = state_c.borrow_mut();
                        st.bs_selected_ship = idx as u8;
                        st.bs_selected_was_unplaced = is_unplaced;
                        if let Some(o) = orient_existing {
                            st.bs_orientation = o;
                        }
                    }
                    update_live_hud(&state_c);
                });
                let _ = btn.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
                cb.forget();
                let _ = tray.append_child(&btn);
            }
        }

        if let Some(el) = doc.get_element_by_id("bs-rotate-btn") {
            if let Ok(b) = el.dyn_into::<HtmlButtonElement>() {
                b.set_disabled(hud.my_ready);
                b.set_text_content(Some(match orientation {
                    ShipOrientation::Horizontal => "Rotate: Horiz →",
                    ShipOrientation::Vertical => "Rotate: Vert ↓",
                }));
            }
        }
        if let Some(el) = doc.get_element_by_id("bs-random-btn") {
            if let Ok(b) = el.dyn_into::<HtmlButtonElement>() {
                b.set_disabled(hud.my_ready);
            }
        }
        if let Some(el) = doc.get_element_by_id("bs-clear-btn") {
            if let Ok(b) = el.dyn_into::<HtmlButtonElement>() {
                b.set_disabled(hud.my_ready);
            }
        }
        if let Some(el) = doc.get_element_by_id("bs-ready-btn") {
            if let Ok(b) = el.dyn_into::<HtmlButtonElement>() {
                let all_placed = hud.my_ships.iter().all(|s| s.is_some());
                if hud.my_ready {
                    b.set_disabled(false);
                    b.set_class_name("btn btn-secondary bs-cta");
                    b.set_text_content(Some("Edit Fleet (Cancel Ready)"));
                } else {
                    b.set_disabled(!all_placed);
                    b.set_class_name("btn btn-primary bs-cta");
                    b.set_text_content(Some(if all_placed {
                        "READY FOR BATTLE"
                    } else {
                        "Place All Ships First"
                    }));
                }
            }
        }
    } else if let Some(el) = doc.get_element_by_id("bs-fire-btn") {
        if let Ok(b) = el.dyn_into::<HtmlButtonElement>() {
            match hud.phase {
                BattleshipPhase::Battle if hud.is_my_turn => {
                    if let Some((c, r)) = hud.aim_cell {
                        b.set_disabled(false);
                        b.set_class_name("btn bs-btn-fire bs-btn-fire-armed");
                        b.set_text_content(Some(&format!("FIRE AT {}!", bs_format_coord(c, r))));
                    } else {
                        b.set_disabled(true);
                        b.set_class_name("btn bs-btn-fire");
                        b.set_text_content(Some("TAP ENEMY RADAR TO AIM"));
                    }
                }
                BattleshipPhase::ShotResolve => {
                    b.set_disabled(true);
                    b.set_class_name("btn bs-btn-fire");
                    b.set_text_content(Some("SHELL IN FLIGHT..."));
                }
                BattleshipPhase::Finished => {
                    b.set_disabled(true);
                    b.set_class_name("btn bs-btn-fire");
                    b.set_text_content(Some("MATCH COMPLETE!"));
                }
                _ => {
                    b.set_disabled(true);
                    b.set_class_name("btn bs-btn-fire");
                    b.set_text_content(Some(&format!(
                        "WAITING FOR {}...",
                        hud.opponent_name.to_uppercase()
                    )));
                }
            }
        }
    }

    // 5. Redraw 10x10 board canvas
    draw_battleship_phone_board(doc, &hud, selected_ship, tab);
}

fn draw_phone_ship_hull(
    ctx: &CanvasRenderingContext2d,
    ox: f64,
    oy: f64,
    cell: f64,
    ship: PlacedShip,
    fill: &str,
    stroke: &str,
) {
    let horiz = ship.orientation == ShipOrientation::Horizontal;
    let pad = cell * 0.14;
    let x = ox + (ship.col as f64) * cell + pad;
    let y = oy + (ship.row as f64) * cell + pad;
    let w = (if horiz { ship.length } else { 1 } as f64) * cell - pad * 2.0;
    let h = (if horiz { 1 } else { ship.length } as f64) * cell - pad * 2.0;

    ctx.set_fill_style_str(fill);
    ctx.set_stroke_style_str(stroke);
    ctx.set_line_width(2.5);
    ctx.fill_rect(x, y, w, h);
    ctx.stroke_rect(x, y, w, h);
}

fn draw_battleship_phone_board(
    doc: &Document,
    hud: &BattleshipHudState,
    selected_ship: u8,
    tab: BattleshipTab,
) {
    let Some(el) = doc.get_element_by_id("bs-board") else {
        return;
    };
    let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
        return;
    };
    let rect = canvas.get_bounding_client_rect();
    let css_side = rect.width().min(rect.height()).max(160.0);
    let dpr = window()
        .map(|w| w.device_pixel_ratio().clamp(1.0, 2.0))
        .unwrap_or(1.0);
    let px_side = (css_side * dpr).round() as u32;
    if canvas.width() != px_side || canvas.height() != px_side {
        canvas.set_width(px_side);
        canvas.set_height(px_side);
    }

    let Ok(Some(ctx_obj)) = canvas.get_context("2d") else {
        return;
    };
    let Ok(ctx) = ctx_obj.dyn_into::<CanvasRenderingContext2d>() else {
        return;
    };

    ctx.save();
    let _ = ctx.scale(dpr, dpr);

    let n = hud.grid_size.max(1) as usize;
    let ox = BS_LABEL_MARGIN;
    let oy = BS_LABEL_MARGIN;
    let grid_px = (css_side - BS_LABEL_MARGIN - 4.0).max(100.0);
    let cell = grid_px / (n as f64);

    // Background
    ctx.set_fill_style_str("#071326");
    ctx.fill_rect(0.0, 0.0, css_side, css_side);

    // Coordinate labels
    ctx.set_fill_style_str("#64748b");
    ctx.set_font("700 11px system-ui, sans-serif");
    ctx.set_text_align("center");
    for c in 0..n {
        let ch = ((b'A' + c as u8) as char).to_string();
        let _ = ctx.fill_text(&ch, ox + (c as f64 + 0.5) * cell, oy - 6.0);
    }
    ctx.set_text_align("right");
    for r in 0..n {
        let _ = ctx.fill_text(
            &format!("{}", r + 1),
            ox - 6.0,
            oy + (r as f64 + 0.5) * cell + 4.0,
        );
    }

    let show_my_fleet = hud.phase == BattleshipPhase::Placement || tab == BattleshipTab::MyFleet;

    // Ocean cells
    for r in 0..n {
        for c in 0..n {
            ctx.set_fill_style_str(if (r + c) % 2 == 0 {
                "#0b203a"
            } else {
                "#0e2645"
            });
            ctx.fill_rect(
                ox + (c as f64) * cell,
                oy + (r as f64) * cell,
                cell - 1.0,
                cell - 1.0,
            );
        }
    }

    // During Placement with no_touching: subtly shade exclusion cells around OTHER placed ships
    if hud.phase == BattleshipPhase::Placement && hud.no_touching && !hud.my_ready {
        let mut blocked = [false; 100];
        for (idx, maybe_ship) in hud.my_ships.iter().enumerate() {
            if idx == selected_ship as usize {
                continue;
            }
            if let Some(ship) = maybe_ship {
                for i in 0..ship.length {
                    let (sc, sr) = match ship.orientation {
                        ShipOrientation::Horizontal => (ship.col + i, ship.row),
                        ShipOrientation::Vertical => (ship.col, ship.row + i),
                    };
                    for dr in -1i32..=1 {
                        for dc in -1i32..=1 {
                            let nc = sc as i32 + dc;
                            let nr = sr as i32 + dr;
                            if nc >= 0 && nr >= 0 && nc < n as i32 && nr < n as i32 {
                                blocked[(nr as usize) * n + (nc as usize)] = true;
                            }
                        }
                    }
                }
            }
        }
        ctx.set_fill_style_str("rgba(148, 163, 184, 0.10)");
        for r in 0..n {
            for c in 0..n {
                if blocked[r * n + c] {
                    ctx.fill_rect(
                        ox + (c as f64) * cell + 1.0,
                        oy + (r as f64) * cell + 1.0,
                        cell - 3.0,
                        cell - 3.0,
                    );
                }
            }
        }
    }

    // Draw ships (either My Fleet or Enemy Sunk Ships)
    if show_my_fleet {
        for (idx, maybe_ship) in hud.my_ships.iter().enumerate() {
            if let Some(ship) = maybe_ship {
                let is_sel = hud.phase == BattleshipPhase::Placement && idx as u8 == selected_ship;
                let (fill, stroke) = if ship.sunk {
                    ("#334155", "#ef4444")
                } else if is_sel {
                    ("#0891b2", "#facc15")
                } else {
                    ("#0e7490", "#38bdf8")
                };
                draw_phone_ship_hull(&ctx, ox, oy, cell, *ship, fill, stroke);
            }
        }
    } else {
        for &ship in &hud.enemy_sunk_ships {
            draw_phone_ship_hull(&ctx, ox, oy, cell, ship, "#334155", "#ef4444");
        }
    }

    // Draw shot markers
    let cells = if show_my_fleet {
        &hud.my_board_shots
    } else {
        &hud.enemy_board
    };
    for r in 0..n {
        for c in 0..n {
            let st = cells.get(r * n + c).copied().unwrap_or(PublicCell::Unknown);
            let mx = ox + (c as f64 + 0.5) * cell;
            let my = oy + (r as f64 + 0.5) * cell;
            match st {
                PublicCell::Unknown => {}
                PublicCell::Cleared => {
                    ctx.set_fill_style_str("rgba(100, 116, 139, 0.7)");
                    ctx.begin_path();
                    let _ = ctx.arc(mx, my, cell * 0.10, 0.0, std::f64::consts::TAU);
                    ctx.fill();
                }
                PublicCell::Miss => {
                    ctx.set_stroke_style_str("#7dd3fc");
                    ctx.set_line_width(2.0);
                    ctx.begin_path();
                    let _ = ctx.arc(mx, my, cell * 0.28, 0.0, std::f64::consts::TAU);
                    ctx.stroke();
                }
                PublicCell::Hit => {
                    ctx.set_fill_style_str("rgba(234, 88, 12, 0.35)");
                    ctx.begin_path();
                    let _ = ctx.arc(mx, my, cell * 0.36, 0.0, std::f64::consts::TAU);
                    ctx.fill();
                    ctx.set_stroke_style_str("#f97316");
                    ctx.set_line_width(3.0);
                    let d = cell * 0.24;
                    ctx.begin_path();
                    ctx.move_to(mx - d, my - d);
                    ctx.line_to(mx + d, my + d);
                    ctx.move_to(mx + d, my - d);
                    ctx.line_to(mx - d, my + d);
                    ctx.stroke();
                }
                PublicCell::Sunk => {
                    ctx.set_stroke_style_str("#ef4444");
                    ctx.set_line_width(2.5);
                    let d = cell * 0.20;
                    ctx.begin_path();
                    ctx.move_to(mx - d, my - d);
                    ctx.line_to(mx + d, my + d);
                    ctx.move_to(mx + d, my - d);
                    ctx.line_to(mx - d, my + d);
                    ctx.stroke();
                }
            }
        }
    }

    // Draw aiming crosshair on Enemy Radar
    if !show_my_fleet && hud.phase == BattleshipPhase::Battle && hud.is_my_turn {
        if let Some((ac, ar)) = hud.aim_cell {
            let ax = ox + (ac as f64) * cell;
            let ay = oy + (ar as f64) * cell;
            let mx = ax + cell * 0.5;
            let my = ay + cell * 0.5;
            ctx.set_fill_style_str("rgba(250, 204, 21, 0.22)");
            ctx.fill_rect(ax + 1.0, ay + 1.0, cell - 2.0, cell - 2.0);
            ctx.set_stroke_style_str("#facc15");
            ctx.set_line_width(2.5);
            ctx.stroke_rect(ax + 1.5, ay + 1.5, cell - 3.0, cell - 3.0);
            ctx.begin_path();
            let _ = ctx.arc(mx, my, cell * 0.30, 0.0, std::f64::consts::TAU);
            ctx.stroke();
        }
    }

    // Outer board frame
    ctx.set_stroke_style_str(if hud.is_my_turn && !show_my_fleet {
        "#22d3ee"
    } else {
        "#263656"
    });
    ctx.set_line_width(2.0);
    ctx.stroke_rect(ox, oy, grid_px, grid_px);

    ctx.restore();
}

fn update_live_hud(state: &Rc<RefCell<ControllerState>>) {
    let Ok(win) = window() else { return };
    let Ok(doc) = document(&win) else { return };
    let Some(el) = doc.get_element_by_id("live-hud-text") else {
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
        Some(GameHudSnapshot::Battleship(_)) => {
            drop(st);
            update_battleship_ui(&doc, state);
        }
        None => {}
    }
}

fn render_post_game(doc: &Document, root: &Element, state: &Rc<RefCell<ControllerState>>) {
    let summary = {
        let st = state.borrow();
        st.outcome
            .as_ref()
            .map(|o| o.summary.clone())
            .unwrap_or_else(|| "Match complete!".into())
    };

    let card = doc.create_element("section").unwrap();
    card.set_class_name("card");
    card.set_inner_html(&format!(
        "<h1 class=\"title\">MATCH OVER</h1>\
         <p class=\"result-text\">{}</p>",
        escape_html(&summary)
    ));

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

    append_host_sleep_button(doc, &card, state);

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

fn trigger_goal_vibrate() {
    call_window_helper("__couchdeckVibrateGoal");
}

fn load_air_hockey_prefs(win: &Window) -> (AirHockeyControlMode, f32) {
    let Ok(Some(storage)) = win.local_storage() else {
        return (
            AirHockeyControlMode::Absolute,
            AIR_HOCKEY_DEFAULT_SENSITIVITY,
        );
    };
    let mode = match storage
        .get_item("couchdeck_ah_mode")
        .ok()
        .flatten()
        .as_deref()
    {
        Some("relative") => AirHockeyControlMode::Relative,
        _ => AirHockeyControlMode::Absolute,
    };
    let sens = storage
        .get_item("couchdeck_ah_sens")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<f32>().ok())
        .map(|v| v.clamp(AIR_HOCKEY_MIN_SENSITIVITY, AIR_HOCKEY_MAX_SENSITIVITY))
        .unwrap_or(AIR_HOCKEY_DEFAULT_SENSITIVITY);
    (mode, sens)
}

fn save_air_hockey_prefs(win: &Window, mode: AirHockeyControlMode, sens: f32) {
    if let Ok(Some(storage)) = win.local_storage() {
        let mode_str = match mode {
            AirHockeyControlMode::Absolute => "absolute",
            AirHockeyControlMode::Relative => "relative",
        };
        let _ = storage.set_item("couchdeck_ah_mode", mode_str);
        let _ = storage.set_item("couchdeck_ah_sens", &format!("{:.1}", sens));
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

#[allow(dead_code)]
fn _touch_html_element(_el: &HtmlElement) {}
