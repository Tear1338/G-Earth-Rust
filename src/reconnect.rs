//! Session auto-reconnect and last room / tile restoration state machine.
//!
//! Tracks the user's current room (`OpenFlatConnection` / `RoomReady`) and avatar
//! tile (`MoveAvatar`) across EVA_WIRE sessions (Classic HTML5, Flash, Nitro, City, Unity).
//! When a session drops unexpectedly:
//! - For single-session TCP modes (Flash / Origins), schedules automatic re-attachment.
//! - For all modes, arms room restoration so once the client re-authenticates
//!   (`AuthenticationOK` / `UserObject`), G-Earth automatically rejoins the last room
//!   (preserving room password if one was used) and walks back to the last tile.

use crate::{
    packet::{Direction, Message, Packet, PacketFormat},
    packet_info::PacketInfoManager,
};
use std::time::{Duration, Instant};

const REARM_DELAY: Duration = Duration::from_secs(2);
const REJOIN_ROOM_DELAY: Duration = Duration::from_millis(1200);
const RESTORE_TILE_DELAY: Duration = Duration::from_millis(900);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconnectAction {
    /// Re-arm a single-session TCP attachment (Flash / Origins) after an unexpected drop.
    RearmConnection,
    /// Inject an outgoing packet to restore the user's room or tile.
    SendPacket { packet: Packet, label: String },
}

#[derive(Clone, Debug, Default)]
pub struct AutoReconnectState {
    last_room_id: Option<i32>,
    last_room_password: String,
    last_tile: Option<(i32, i32)>,
    in_room: bool,
    awaiting_rejoin: bool,
    rejoin_room_at: Option<Instant>,
    pending_move_tile: Option<(i32, i32)>,
    move_tile_at: Option<Instant>,
    rearm_at: Option<Instant>,
}

impl AutoReconnectState {
    pub fn last_room_id(&self) -> Option<i32> {
        self.last_room_id
    }

    pub fn last_tile(&self) -> Option<(i32, i32)> {
        self.last_tile
    }

    pub fn has_pending_timers(&self) -> bool {
        self.rejoin_room_at.is_some() || self.move_tile_at.is_some() || self.rearm_at.is_some()
    }

    pub fn clear_memorized_location(&mut self) {
        self.last_room_id = None;
        self.last_room_password.clear();
        self.last_tile = None;
        self.in_room = false;
        self.awaiting_rejoin = false;
        self.rejoin_room_at = None;
        self.pending_move_tile = None;
        self.move_tile_at = None;
    }

    /// Compact human-readable summary of the memorized location (e.g. `#12345 (10, 8)`).
    pub fn location_summary(&self) -> Option<String> {
        let room_id = self.last_room_id?;
        match self.last_tile {
            Some((x, y)) => Some(format!("#{room_id} ({x}, {y})")),
            None => Some(format!("#{room_id}")),
        }
    }

    /// Observe an intercepted packet to track room/tile changes and trigger post-auth restore.
    pub fn observe_packet(
        &mut self,
        msg: &Message,
        packet_info: &PacketInfoManager,
        auto_rejoin_enabled: bool,
        now: Instant,
    ) {
        if msg.blocked {
            return;
        }
        let names: Vec<&str> = packet_info
            .by_header(msg.direction, msg.packet.header())
            .filter_map(|info| info.name.as_deref())
            .collect();
        if names.is_empty() {
            return;
        }
        for name in names {
            match (msg.direction, name) {
                (Direction::ToServer, "OpenFlatConnection") => {
                    let mut pkt = msg.packet.clone();
                    pkt.reset();
                    if let Ok(room_id) = pkt.read_i32() {
                        let password = pkt.read_string().unwrap_or_default();
                        if self.last_room_id != Some(room_id) {
                            self.last_tile = None;
                        }
                        self.last_room_id = Some(room_id);
                        self.last_room_password = password;
                    }
                    return;
                }
                (Direction::ToServer, "MoveAvatar") => {
                    if self.in_room || self.last_room_id.is_some() {
                        let mut pkt = msg.packet.clone();
                        pkt.reset();
                        if let (Ok(x), Ok(y)) = (pkt.read_i32(), pkt.read_i32()) {
                            if (0..=256).contains(&x) && (0..=256).contains(&y) {
                                self.last_tile = Some((x, y));
                            }
                        }
                    }
                    return;
                }
                (Direction::ToClient, "AuthenticationOK" | "UserObject") => {
                    if auto_rejoin_enabled
                        && self.awaiting_rejoin
                        && self.rejoin_room_at.is_none()
                        && self.last_room_id.is_some()
                    {
                        self.rejoin_room_at = Some(now + REJOIN_ROOM_DELAY);
                    }
                    return;
                }
                (Direction::ToClient, "RoomReady") => {
                    let mut pkt = msg.packet.clone();
                    pkt.reset();
                    if let (Ok(_room_type), Ok(room_id)) = (pkt.read_string(), pkt.read_i32()) {
                        self.in_room = true;
                        self.rejoin_room_at = None;
                        if self.awaiting_rejoin && self.last_room_id == Some(room_id) {
                            self.awaiting_rejoin = false;
                            if auto_rejoin_enabled {
                                if let Some(tile) = self.last_tile {
                                    self.pending_move_tile = Some(tile);
                                    self.move_tile_at = Some(now + RESTORE_TILE_DELAY);
                                }
                            }
                        } else if self.last_room_id != Some(room_id) {
                            self.last_room_id = Some(room_id);
                            self.last_room_password.clear();
                            self.last_tile = None;
                            self.awaiting_rejoin = false;
                        }
                    }
                    return;
                }
                (Direction::ToClient, "CloseConnection") => {
                    // User voluntarily returned to hotel view while connected.
                    if self.in_room {
                        self.clear_memorized_location();
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    /// Record an unexpected session drop (`Event::Disconnected`).
    pub fn on_unexpected_disconnect(
        &mut self,
        auto_reconnect: bool,
        auto_rejoin_room: bool,
        single_session_tcp: bool,
        now: Instant,
    ) {
        self.in_room = false;
        self.rejoin_room_at = None;
        self.pending_move_tile = None;
        self.move_tile_at = None;
        if auto_reconnect && auto_rejoin_room && self.last_room_id.is_some() {
            self.awaiting_rejoin = true;
        }
        if auto_reconnect && single_session_tcp {
            self.rearm_at = Some(now + REARM_DELAY);
        }
    }

    /// Cancel all pending auto-reconnect timers when the user explicitly clicks Abort / Stop.
    pub fn on_manual_stop(&mut self) {
        self.in_room = false;
        self.awaiting_rejoin = false;
        self.rejoin_room_at = None;
        self.pending_move_tile = None;
        self.move_tile_at = None;
        self.rearm_at = None;
    }

    /// Return any auto-reconnect actions whose delay has elapsed at `now`.
    pub fn poll_due_actions(
        &mut self,
        packet_info: &PacketInfoManager,
        format: PacketFormat,
        connected: bool,
        now: Instant,
    ) -> Vec<ReconnectAction> {
        let mut actions = Vec::new();

        if let Some(at) = self.rearm_at {
            if now >= at {
                self.rearm_at = None;
                if !connected {
                    actions.push(ReconnectAction::RearmConnection);
                }
            }
        }

        if connected && format == PacketFormat::EvaWire {
            if let Some(at) = self.rejoin_room_at {
                if now >= at {
                    self.rejoin_room_at = None;
                    if let Some(room_id) = self.last_room_id {
                        if let Some(info) =
                            packet_info.by_name(Direction::ToServer, "OpenFlatConnection")
                        {
                            let mut pkt = Packet::new(info.header);
                            if pkt.put_i32(room_id).is_ok()
                                && pkt.put_string(&self.last_room_password).is_ok()
                                && pkt.put_i32(-1).is_ok()
                            {
                                actions.push(ReconnectAction::SendPacket {
                                    packet: pkt,
                                    label: format!("Rejoining room #{room_id}"),
                                });
                            }
                        }
                    }
                }
            }

            if let Some(at) = self.move_tile_at {
                if now >= at {
                    self.move_tile_at = None;
                    if let Some((x, y)) = self.pending_move_tile.take() {
                        if let Some(info) = packet_info.by_name(Direction::ToServer, "MoveAvatar") {
                            let mut pkt = Packet::new(info.header);
                            if pkt.put_i32(x).is_ok() && pkt.put_i32(y).is_ok() {
                                actions.push(ReconnectAction::SendPacket {
                                    packet: pkt,
                                    label: format!("Restoring tile ({x}, {y})"),
                                });
                            }
                        }
                    }
                }
            }
        }

        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet_info::PacketInfo;

    fn test_packet_info() -> PacketInfoManager {
        PacketInfoManager::new(
            "test",
            vec![
                PacketInfo {
                    header: 2312,
                    hash: None,
                    name: Some("OpenFlatConnection".into()),
                    structure: None,
                    direction: Direction::ToServer,
                    source: "Sulek".into(),
                },
                PacketInfo {
                    header: 3320,
                    hash: None,
                    name: Some("MoveAvatar".into()),
                    structure: None,
                    direction: Direction::ToServer,
                    source: "Sulek".into(),
                },
                PacketInfo {
                    header: 2491,
                    hash: None,
                    name: Some("AuthenticationOK".into()),
                    structure: None,
                    direction: Direction::ToClient,
                    source: "Sulek".into(),
                },
                PacketInfo {
                    header: 2031,
                    hash: None,
                    name: Some("RoomReady".into()),
                    structure: None,
                    direction: Direction::ToClient,
                    source: "Sulek".into(),
                },
                PacketInfo {
                    header: 122,
                    hash: None,
                    name: Some("CloseConnection".into()),
                    structure: None,
                    direction: Direction::ToClient,
                    source: "Sulek".into(),
                },
            ],
        )
    }

    #[test]
    fn tracks_room_password_and_tile_and_restores_after_unexpected_disconnect() {
        let info = test_packet_info();
        let mut state = AutoReconnectState::default();
        let t0 = Instant::now();

        // 1. User enters room #424242 with password "secret" and walks to (12, 7).
        let mut open = Packet::new(2312);
        open.put_i32(424242).unwrap();
        open.put_string("secret").unwrap();
        open.put_i32(-1).unwrap();
        state.observe_packet(
            &Message {
                direction: Direction::ToServer,
                packet: open,
                index: 1,
                blocked: false,
            },
            &info,
            true,
            t0,
        );

        let mut ready = Packet::new(2031);
        ready.put_string("model_a").unwrap();
        ready.put_i32(424242).unwrap();
        state.observe_packet(
            &Message {
                direction: Direction::ToClient,
                packet: ready.clone(),
                index: 2,
                blocked: false,
            },
            &info,
            true,
            t0,
        );

        let mut mv = Packet::new(3320);
        mv.put_i32(12).unwrap();
        mv.put_i32(7).unwrap();
        state.observe_packet(
            &Message {
                direction: Direction::ToServer,
                packet: mv,
                index: 3,
                blocked: false,
            },
            &info,
            true,
            t0,
        );
        assert_eq!(state.location_summary().as_deref(), Some("#424242 (12, 7)"));

        // 2. Session crashes unexpectedly.
        state.on_unexpected_disconnect(true, true, true, t0);
        assert!(state.has_pending_timers());

        // Single-session TCP re-arm fires after 2s.
        assert!(state
            .poll_due_actions(
                &info,
                PacketFormat::EvaWire,
                false,
                t0 + Duration::from_secs(1)
            )
            .is_empty());
        assert_eq!(
            state.poll_due_actions(
                &info,
                PacketFormat::EvaWire,
                false,
                t0 + Duration::from_secs(2)
            ),
            vec![ReconnectAction::RearmConnection]
        );

        // 3. New session authenticates -> schedules OpenFlatConnection(424242, "secret", -1).
        let auth = Packet::new(2491);
        let t1 = t0 + Duration::from_secs(5);
        state.observe_packet(
            &Message {
                direction: Direction::ToClient,
                packet: auth,
                index: 4,
                blocked: false,
            },
            &info,
            true,
            t1,
        );
        let actions = state.poll_due_actions(
            &info,
            PacketFormat::EvaWire,
            true,
            t1 + Duration::from_millis(1300),
        );
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ReconnectAction::SendPacket { packet, .. } => {
                let mut p = packet.clone();
                p.reset();
                assert_eq!(p.header(), 2312);
                assert_eq!(p.read_i32().unwrap(), 424242);
                assert_eq!(p.read_string().unwrap(), "secret");
                assert_eq!(p.read_i32().unwrap(), -1);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // 4. RoomReady arrives for #424242 -> schedules MoveAvatar(12, 7).
        let t2 = t1 + Duration::from_secs(2);
        state.observe_packet(
            &Message {
                direction: Direction::ToClient,
                packet: ready,
                index: 5,
                blocked: false,
            },
            &info,
            true,
            t2,
        );
        let move_actions = state.poll_due_actions(
            &info,
            PacketFormat::EvaWire,
            true,
            t2 + Duration::from_secs(1),
        );
        assert_eq!(move_actions.len(), 1);
        match &move_actions[0] {
            ReconnectAction::SendPacket { packet, .. } => {
                let mut p = packet.clone();
                p.reset();
                assert_eq!(p.header(), 3320);
                assert_eq!(p.read_i32().unwrap(), 12);
                assert_eq!(p.read_i32().unwrap(), 7);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn voluntary_room_exit_and_manual_stop_do_not_rejoin() {
        let info = test_packet_info();
        let mut state = AutoReconnectState::default();
        let t0 = Instant::now();

        let mut ready = Packet::new(2031);
        ready.put_string("model_a").unwrap();
        ready.put_i32(777).unwrap();
        state.observe_packet(
            &Message {
                direction: Direction::ToClient,
                packet: ready,
                index: 1,
                blocked: false,
            },
            &info,
            true,
            t0,
        );
        assert_eq!(state.last_room_id(), Some(777));

        // Leaving room to hotel view clears memorized room.
        state.observe_packet(
            &Message {
                direction: Direction::ToClient,
                packet: Packet::new(122),
                index: 2,
                blocked: false,
            },
            &info,
            true,
            t0,
        );
        assert_eq!(state.last_room_id(), None);

        // Manual stop cancels re-arm timer.
        state.on_unexpected_disconnect(true, true, true, t0);
        assert!(state.has_pending_timers());
        state.on_manual_stop();
        assert!(!state.has_pending_timers());
    }
}
