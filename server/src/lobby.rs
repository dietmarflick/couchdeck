use crate::games::{GameRegistry, PlayerSlot};
use protocol::{
    CarColor, DisplayCalibration, GameId, GameOptionValue, LobbyPhase, LobbySnapshot, PlayerId,
    PlayerInfo, PlayerRole,
};
use rand::Rng;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct ConnectedPlayer {
    pub id: PlayerId,
    pub name: String,
    pub has_entered_name: bool,
    pub role: PlayerRole,
    pub reconnect_id: String,
    pub connected: bool,
    pub seat: Option<u8>,
    pub car_color: CarColor,
}

impl ConnectedPlayer {
    fn to_info(&self) -> PlayerInfo {
        PlayerInfo {
            id: self.id,
            name: if self.has_entered_name {
                self.name.clone()
            } else {
                format!("Player {}", self.id.0)
            },
            role: self.role,
            connected: self.connected,
            seat: self.seat,
            car_color: self.car_color,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JoinOutcome {
    pub player_id: PlayerId,
    pub role: PlayerRole,
    pub reconnect_id: String,
    pub needs_name: bool,
}

/// Authoritative Lobby + QR Pairing + Equal Co-Host state machine.
pub struct LobbyState {
    pub phase: LobbyPhase,
    pub host_token: String,
    pub join_token: String,
    pub selected_game: GameId,
    pub current_options: BTreeMap<String, GameOptionValue>,
    pub invite_qr_visible: bool,
    pub calibration: DisplayCalibration,
    pub calibrating: bool,
    next_player_id: u32,
    players: Vec<ConnectedPlayer>,
}

impl Default for LobbyState {
    fn default() -> Self {
        Self::new()
    }
}

impl LobbyState {
    pub fn new() -> Self {
        let selected_game = GameId::AirHockey;
        Self {
            phase: LobbyPhase::AwaitingHost,
            host_token: random_token(8),
            join_token: random_token(8),
            selected_game,
            current_options: GameRegistry::default_options(selected_game),
            invite_qr_visible: false,
            calibration: DisplayCalibration::default(),
            calibrating: false,
            next_player_id: 1,
            players: Vec::new(),
        }
    }

    pub fn with_calibration(calibration: DisplayCalibration) -> Self {
        let mut s = Self::new();
        s.calibration = calibration.clamped();
        s
    }

    pub fn with_tokens(host_token: impl Into<String>, join_token: impl Into<String>) -> Self {
        let mut s = Self::new();
        s.host_token = host_token.into();
        s.join_token = join_token.into();
        s
    }

    pub fn host_id(&self) -> Option<PlayerId> {
        self.players
            .iter()
            .find(|p| p.role == PlayerRole::Host)
            .map(|p| p.id)
    }

    pub fn player(&self, id: PlayerId) -> Option<&ConnectedPlayer> {
        self.players.iter().find(|p| p.id == id)
    }

    /// Handles a new or reconnecting WebSocket client presenting a QR token.
    pub fn connect(
        &mut self,
        token: &str,
        reconnect_id: Option<&str>,
    ) -> Result<JoinOutcome, String> {
        // Reconnect existing player if reconnect_id matches.
        if let Some(rid) = reconnect_id {
            if let Some(existing) = self.players.iter_mut().find(|p| p.reconnect_id == rid) {
                existing.connected = true;
                return Ok(JoinOutcome {
                    player_id: existing.id,
                    role: existing.role,
                    reconnect_id: existing.reconnect_id.clone(),
                    needs_name: !existing.has_entered_name,
                });
            }
        }

        let role = if token == self.host_token || token == self.join_token {
            if self.phase == LobbyPhase::Playing {
                return Err("Match is currently in progress.".into());
            }
            let meta = GameRegistry::metadata(self.selected_game);
            if self.players.len() >= meta.max_players as usize {
                return Err(format!(
                    "Lobby is full ({} players max for {}).",
                    meta.max_players, meta.name
                ));
            }
            // Equal couch controls: every connected player can manage games, options,
            // calibration, and abort matches.
            PlayerRole::Host
        } else {
            return Err("Invalid or expired QR code token.".into());
        };

        let id = PlayerId(self.next_player_id);
        self.next_player_id += 1;
        let seat = self.next_free_seat();
        let car_color = self.next_free_car_color();
        let rid = random_token(12);

        self.players.push(ConnectedPlayer {
            id,
            name: String::new(),
            has_entered_name: false,
            role,
            reconnect_id: rid.clone(),
            connected: true,
            seat: Some(seat),
            car_color,
        });

        if self.phase == LobbyPhase::AwaitingHost {
            self.phase = LobbyPhase::Lobby;
            self.invite_qr_visible = true;
        }

        Ok(JoinOutcome {
            player_id: id,
            role,
            reconnect_id: rid,
            needs_name: true,
        })
    }

    pub fn set_name(&mut self, player_id: PlayerId, raw_name: &str) -> Result<(), String> {
        let trimmed: String = raw_name
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(16)
            .collect();
        if trimmed.is_empty() {
            return Err("Please enter a display name (1-16 characters).".into());
        }
        let player = self
            .players
            .iter_mut()
            .find(|p| p.id == player_id)
            .ok_or_else(|| "Unknown player".to_string())?;
        player.name = trimmed;
        player.has_entered_name = true;
        Ok(())
    }

    pub fn set_car_color(&mut self, player_id: PlayerId, color: CarColor) -> Result<(), String> {
        if self.phase == LobbyPhase::Playing {
            return Err("Cannot change car color while playing.".into());
        }
        if !self.players.iter().any(|p| p.id == player_id) {
            return Err("Unknown player".into());
        }
        if let Some(owner) = self
            .players
            .iter()
            .find(|p| p.id != player_id && p.connected && p.car_color == color)
        {
            let owner_name = if owner.has_entered_name {
                owner.name.clone()
            } else {
                format!("Player {}", owner.id.0)
            };
            return Err(format!(
                "{} is already taken by {}.",
                color.label(),
                owner_name
            ));
        }
        if let Some(player) = self.players.iter_mut().find(|p| p.id == player_id) {
            player.car_color = color;
        }
        Ok(())
    }

    pub fn select_game(&mut self, actor: PlayerId, game_id: GameId) -> Result<(), String> {
        self.require_connected_player(actor)?;
        if self.phase == LobbyPhase::Playing {
            return Err("Cannot change game while playing.".into());
        }
        self.selected_game = game_id;
        self.current_options = GameRegistry::default_options(game_id);
        Ok(())
    }

    pub fn set_option(
        &mut self,
        actor: PlayerId,
        key: String,
        value: GameOptionValue,
    ) -> Result<(), String> {
        self.require_connected_player(actor)?;
        if self.phase == LobbyPhase::Playing {
            return Err("Cannot change options while playing.".into());
        }
        let meta = GameRegistry::metadata(self.selected_game);
        let spec = meta
            .options
            .iter()
            .find(|s| s.key == key)
            .ok_or_else(|| format!("Unknown option '{}'", key))?;
        spec.validate(&value)?;
        self.current_options.insert(key, value);
        Ok(())
    }

    pub fn toggle_invite_qr(&mut self, actor: PlayerId, visible: bool) -> Result<(), String> {
        self.require_connected_player(actor)?;
        self.invite_qr_visible = visible;
        Ok(())
    }

    pub fn set_calibration_mode(&mut self, actor: PlayerId, active: bool) -> Result<(), String> {
        self.require_connected_player(actor)?;
        if self.phase == LobbyPhase::Playing && active {
            return Err("Cannot open screen calibration while playing.".into());
        }
        self.calibrating = active;
        Ok(())
    }

    pub fn set_calibration(
        &mut self,
        actor: PlayerId,
        calibration: DisplayCalibration,
    ) -> Result<DisplayCalibration, String> {
        self.require_connected_player(actor)?;
        self.calibration = calibration.clamped();
        Ok(self.calibration)
    }

    pub fn start_game(&mut self, actor: PlayerId) -> Result<Vec<PlayerSlot>, String> {
        self.require_connected_player(actor)?;
        if self.phase == LobbyPhase::Playing {
            return Err("Game already running.".into());
        }
        let (can_start, reason) = self.evaluate_start_readiness();
        if !can_start {
            return Err(reason.unwrap_or_else(|| "Cannot start game yet.".into()));
        }

        let mut slots: Vec<PlayerSlot> = self
            .players
            .iter()
            .filter(|p| p.connected && p.has_entered_name)
            .enumerate()
            .map(|(idx, p)| PlayerSlot {
                id: p.id,
                name: p.name.clone(),
                seat: p.seat.unwrap_or(idx as u8),
                car_color: p.car_color,
            })
            .collect();
        slots.sort_by_key(|s| s.seat);

        self.phase = LobbyPhase::Playing;
        self.invite_qr_visible = false;
        self.calibrating = false;
        Ok(slots)
    }

    pub fn abort_game(&mut self, actor: PlayerId) -> Result<String, String> {
        self.require_connected_player(actor)?;
        if self.phase != LobbyPhase::Playing {
            return Err("No match is currently running.".into());
        }
        let actor_name = self
            .player(actor)
            .map(|p| {
                if p.has_entered_name {
                    p.name.clone()
                } else {
                    format!("Player {}", p.id.0)
                }
            })
            .unwrap_or_else(|| "A player".into());
        self.prune_disconnected_and_return_to_lobby();
        Ok(actor_name)
    }

    pub fn admin_abort_game(&mut self) -> bool {
        if self.phase != LobbyPhase::Playing {
            return false;
        }
        self.prune_disconnected_and_return_to_lobby();
        true
    }

    pub fn finish_game(&mut self) {
        if self.phase == LobbyPhase::Playing {
            self.phase = LobbyPhase::PostGame;
        }
    }

    pub fn return_to_lobby(&mut self, actor: PlayerId) -> Result<(), String> {
        self.require_connected_player(actor)?;
        self.prune_disconnected_and_return_to_lobby();
        Ok(())
    }

    fn prune_disconnected_and_return_to_lobby(&mut self) {
        self.players.retain(|p| p.connected);
        if self.players.is_empty() {
            self.phase = LobbyPhase::AwaitingHost;
            self.invite_qr_visible = false;
            self.calibrating = false;
        } else {
            self.phase = LobbyPhase::Lobby;
            self.invite_qr_visible = true;
        }
    }

    pub fn disconnect(&mut self, player_id: PlayerId) {
        if let Some(p) = self.players.iter_mut().find(|p| p.id == player_id) {
            p.connected = false;
        }
        // In Lobby (not mid-match), remove disconnected players cleanly; if everyone leaves,
        // reset to AwaitingHost so a new scan can claim the room.
        if self.phase != LobbyPhase::Playing {
            self.players.retain(|p| p.connected);
            if self.players.is_empty() {
                self.phase = LobbyPhase::AwaitingHost;
                self.invite_qr_visible = false;
                self.calibrating = false;
            }
        }
    }

    pub fn active_qr(&self, base_url: &str) -> (Option<String>, Option<String>) {
        match self.phase {
            LobbyPhase::AwaitingHost => (
                Some(format!("{}/?token={}", base_url, self.join_token)),
                Some("Scan to JOIN".into()),
            ),
            LobbyPhase::Lobby if self.invite_qr_visible => (
                Some(format!("{}/?token={}", base_url, self.join_token)),
                Some("Scan to JOIN".into()),
            ),
            _ => (None, None),
        }
    }

    pub fn snapshot(&self) -> LobbySnapshot {
        let (can_start, start_block_reason) = self.evaluate_start_readiness();
        LobbySnapshot {
            phase: self.phase,
            players: self.players.iter().map(ConnectedPlayer::to_info).collect(),
            selected_game: self.selected_game,
            available_games: GameRegistry::available_games(),
            current_options: self.current_options.clone(),
            invite_qr_visible: self.invite_qr_visible,
            host_id: self.host_id(),
            can_start,
            start_block_reason,
            calibration: self.calibration,
            calibrating: self.calibrating,
        }
    }

    pub fn is_connected_player(&self, actor: PlayerId) -> bool {
        self.players.iter().any(|p| p.id == actor && p.connected)
    }

    fn require_connected_player(&self, actor: PlayerId) -> Result<(), String> {
        if self.is_connected_player(actor) {
            Ok(())
        } else {
            Err("Only connected players can perform this action.".into())
        }
    }

    fn evaluate_start_readiness(&self) -> (bool, Option<String>) {
        let meta = GameRegistry::metadata(self.selected_game);
        let ready_count = self
            .players
            .iter()
            .filter(|p| p.connected && p.has_entered_name)
            .count();

        if ready_count < meta.min_players as usize {
            let noun = if meta.min_players == 1 {
                "player"
            } else {
                "players"
            };
            return (
                false,
                Some(format!(
                    "Need {} named {} to start {} ({} ready).",
                    meta.min_players, noun, meta.name, ready_count
                )),
            );
        }
        if ready_count > meta.max_players as usize {
            return (
                false,
                Some(format!(
                    "Too many players for {} (max {}).",
                    meta.name, meta.max_players
                )),
            );
        }
        (true, None)
    }

    fn next_free_seat(&self) -> u8 {
        for seat in 0..16u8 {
            if !self.players.iter().any(|p| p.seat == Some(seat)) {
                return seat;
            }
        }
        self.players.len() as u8
    }

    fn next_free_car_color(&self) -> CarColor {
        for color in CarColor::ALL {
            if !self
                .players
                .iter()
                .any(|p| p.connected && p.car_color == color)
            {
                return color;
            }
        }
        CarColor::Red
    }
}

fn random_token(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    (0..len)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::air_hockey::{OPT_MATCH_DURATION, OPT_OBSTACLE_COUNT};

    #[test]
    fn equal_cohost_pairing_options_start_and_abort_flow() {
        let mut lobby = LobbyState::with_tokens("HOST1234", "JOIN5678");
        assert_eq!(lobby.phase, LobbyPhase::AwaitingHost);

        // Anyone can join first with either join_token or host_token and immediately act as host.
        let p1 = lobby.connect("JOIN5678", None).unwrap();
        assert_eq!(p1.role, PlayerRole::Host);
        assert_eq!(lobby.phase, LobbyPhase::Lobby);
        assert!(lobby.invite_qr_visible);

        // Second player can also join with host_token (or join_token) without rejection.
        let p2 = lobby.connect("HOST1234", None).unwrap();
        assert_eq!(p2.role, PlayerRole::Host);

        // Both players enter names and EITHER player can adjust options, change games, start, and abort.
        lobby.set_name(p1.player_id, "Dietmar").unwrap();
        lobby.set_name(p2.player_id, "Alex").unwrap();

        lobby
            .set_option(
                p1.player_id,
                OPT_MATCH_DURATION.into(),
                GameOptionValue::Int(90),
            )
            .unwrap();
        lobby
            .set_option(
                p2.player_id,
                OPT_OBSTACLE_COUNT.into(),
                GameOptionValue::Int(2),
            )
            .unwrap();

        // Out-of-range option is still rejected.
        assert!(lobby
            .set_option(
                p2.player_id,
                OPT_OBSTACLE_COUNT.into(),
                GameOptionValue::Int(99),
            )
            .is_err());

        // Third player rejected because Air Hockey max_players == 2.
        assert!(lobby.connect("JOIN5678", None).is_err());

        // Player 2 starts the match cleanly.
        let slots = lobby.start_game(p2.player_id).unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(lobby.phase, LobbyPhase::Playing);

        // Player 1 disconnects mid-match; Player 2 aborts -> returns to Lobby and prunes P1.
        lobby.disconnect(p1.player_id);
        let aborted_by = lobby.abort_game(p2.player_id).unwrap();
        assert_eq!(aborted_by, "Alex");
        assert_eq!(lobby.phase, LobbyPhase::Lobby);
        assert_eq!(lobby.snapshot().players.len(), 1);

        // Player 2 can switch game to Top-Down Racer and update calibration.
        lobby
            .select_game(p2.player_id, GameId::TopDownRacer)
            .unwrap();
        let cal = lobby
            .set_calibration(
                p2.player_id,
                DisplayCalibration {
                    left_tenths: 30,
                    right_tenths: 30,
                    top_tenths: 20,
                    bottom_tenths: 20,
                },
            )
            .unwrap();
        assert_eq!(cal.left_tenths, 30);
    }

    #[test]
    fn disconnect_all_resets_to_awaiting_host() {
        let mut lobby = LobbyState::with_tokens("HOST", "JOIN");
        let host = lobby.connect("HOST", None).unwrap();
        lobby.disconnect(host.player_id);
        assert_eq!(lobby.phase, LobbyPhase::AwaitingHost);
        assert!(lobby.host_id().is_none());
    }

    #[test]
    fn top_down_racer_unique_colors_and_1_to_4_players() {
        let mut lobby = LobbyState::with_tokens("HOST", "JOIN");
        let host = lobby.connect("HOST", None).unwrap();
        lobby.set_name(host.player_id, "Dietmar").unwrap();
        lobby
            .select_game(host.player_id, GameId::TopDownRacer)
            .unwrap();

        // 1-player Time Trial is immediately startable
        assert!(lobby.snapshot().can_start);

        let host_color = lobby.player(host.player_id).unwrap().car_color;
        let p2 = lobby.connect("JOIN", None).unwrap();
        lobby.set_name(p2.player_id, "Alex").unwrap();
        let p2_color = lobby.player(p2.player_id).unwrap().car_color;
        assert_ne!(host_color, p2_color, "auto-assigned colors must be unique");

        // Duplicate color is rejected
        assert!(lobby.set_car_color(p2.player_id, host_color).is_err());

        // Switching to a free color succeeds
        lobby.set_car_color(p2.player_id, CarColor::Yellow).unwrap();
        assert_eq!(
            lobby.player(p2.player_id).unwrap().car_color,
            CarColor::Yellow
        );

        // Players 3 and 4 can join, 5th is rejected
        let p3 = lobby.connect("JOIN", None).unwrap();
        lobby.set_name(p3.player_id, "Sam").unwrap();
        let p4 = lobby.connect("JOIN", None).unwrap();
        lobby.set_name(p4.player_id, "Mia").unwrap();
        assert!(lobby.connect("JOIN", None).is_err());

        // Disconnecting p2 frees Yellow for p3
        lobby.disconnect(p2.player_id);
        lobby.set_car_color(p3.player_id, CarColor::Yellow).unwrap();
        assert_eq!(
            lobby.player(p3.player_id).unwrap().car_color,
            CarColor::Yellow
        );

        // Start race with 3 players
        let slots = lobby.start_game(host.player_id).unwrap();
        assert_eq!(slots.len(), 3);
    }

    #[test]
    fn battleship_supports_1_to_2_players_and_ruleset_options() {
        use crate::games::battleship::{OPT_BONUS_SHOT, OPT_FLEET_PRESET, OPT_NO_TOUCHING};

        let mut lobby = LobbyState::with_tokens("HOST", "JOIN");
        let host = lobby.connect("HOST", None).unwrap();
        lobby.set_name(host.player_id, "Dietmar").unwrap();
        lobby
            .select_game(host.player_id, GameId::Battleship)
            .unwrap();

        // 1P vs Admiral Bot is immediately startable
        assert!(lobby.snapshot().can_start);

        // Configure German 10-ship preset, no_touching, bonus_shot
        lobby
            .set_option(
                host.player_id,
                OPT_FLEET_PRESET.into(),
                GameOptionValue::Choice(1),
            )
            .unwrap();
        lobby
            .set_option(
                host.player_id,
                OPT_NO_TOUCHING.into(),
                GameOptionValue::Bool(true),
            )
            .unwrap();
        lobby
            .set_option(
                host.player_id,
                OPT_BONUS_SHOT.into(),
                GameOptionValue::Bool(false),
            )
            .unwrap();

        // 2nd player can join, 3rd player is rejected (max_players == 2)
        let p2 = lobby.connect("JOIN", None).unwrap();
        lobby.set_name(p2.player_id, "Alex").unwrap();
        assert!(lobby.connect("JOIN", None).is_err());

        let slots = lobby.start_game(host.player_id).unwrap();
        assert_eq!(slots.len(), 2);
    }
}
