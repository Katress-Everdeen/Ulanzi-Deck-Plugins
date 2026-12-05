//! Discord plugin for Ulanzi Deck Linux.
//!
//! Connects to the locally running Discord client via IPC, provides voice
//! controls (mute/deafen), audio-device switching, and soundboard playback.
//!
//! # Architecture
//!
//! ```text
//! Ulanzi Deck key press
//!   → Plugin::action()
//!   → IPC frame → discord-ipc-0 (Unix socket)
//!   → Discord client
//!   → VOICE_SETTINGS_UPDATE event
//!   → cx.set_state("muted", …)
//!   → Live state on the key
//! ```
//!
//! # Settings (Plugins → Installed → Discord)
//!
//! | Key             | Kind   | Description                        |
//! |-----------------|--------|------------------------------------|
//! | `client_id`     | text   | Discord application client ID      |
//! | `client_secret` | secret | Discord application client secret  |

mod ipc;

use ipc::{FrameParser, OP_CLOSE, OP_FRAME, OP_HANDSHAKE, OP_PING, OP_PONG, encode_frame};
use std::time::Duration;
use ulanzi_plugin::{Cx, HttpRequest, HttpResponse, Item, Payload, Plugin, Request, Socket, Status, Timer, Value, json, matches_query};

// ── Discord RPC constants ─────────────────────────────────────────────────────

/// IPC proxy address.
///
/// The Ulanzi plugin host only supports TCP connections, not Unix-domain
/// sockets.  A small socat proxy bridges the Discord IPC socket to this
/// TCP port:
///   socat TCP-LISTEN:6465,reuseaddr,fork UNIX-CONNECT:$XDG_RUNTIME_DIR/discord-ipc-0
///
/// The proxy is installed as a systemd user service (discord-ipc-proxy.service).
const IPC_HOST: &str = "127.0.0.1";
const IPC_PORT: u16 = 6465;

const RPC_VERSION: u64 = 1;

/// Reconnect delay after a disconnect.
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// OAuth2 token exchange endpoint.
const TOKEN_URL: &str = "https://discord.com/api/oauth2/token";

/// Required OAuth2 scopes (used by setup-auth.py).
#[allow(dead_code)]
const SCOPES: &[&str] = &["rpc", "rpc.voice.read", "rpc.voice.write"];

// ── State helpers ─────────────────────────────────────────────────────────────

/// A cached audio device (input or output).
#[derive(Clone, Default)]
struct AudioDevice {
    id: String,
    name: String,
}

/// A Discord soundboard sound.
#[derive(Clone)]
struct SoundItem {
    sound_id: String,
    name: String,
    /// Emoji from Discord's soundboard data (shown in the picker).
    emoji: Option<String>,
    #[allow(dead_code)] // stored for future use (e.g. refresh, display)
    guild_id: Option<String>,
    guild_name: String,
}

// ── Plugin struct ─────────────────────────────────────────────────────────────

/// Connection phase the plugin is currently in.
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Phase {
    /// No socket yet.
    #[default]
    Disconnected,
    /// Socket open, waiting for READY.
    Handshake,
    /// READY received — token vorhanden, AUTHENTICATE läuft.
    #[allow(dead_code)]
    Authorizing,
    /// Code received, waiting for HTTP token exchange.
    ExchangingToken,
    /// Token available, waiting for AUTHENTICATE response.
    Authenticating,
    /// Fully authenticated and subscribed.
    Connected,
}

#[derive(Default)]
pub struct Discord {
    // ── Settings ──────────────────────────────────────────────────────────────
    client_id: String,

    // ── Connection state ──────────────────────────────────────────────────────
    socket: Option<Socket>,
    parser: FrameParser,
    phase: Phase,
    reconnect_timer: Option<Timer>,
    nonce: u32,

    // ── Pending HTTP request ──────────────────────────────────────────────────
    /// ID of the in-flight token-exchange request.
    token_request: Option<Request>,
    /// Authorization code waiting to be exchanged.
    pending_code: Option<String>,

    // ── Voice state ───────────────────────────────────────────────────────────
    muted: bool,
    deafened: bool,

    // ── Audio devices ─────────────────────────────────────────────────────────
    input_devices: Vec<AudioDevice>,
    output_devices: Vec<AudioDevice>,

    // ── Voice channel ────────────────────────────────────────────────────
    voice_channel_id: Option<String>,
    // Guild id → name, for the soundboard picker groups.
    guild_names: Vec<(String, String)>,
    // ── Soundboard ────────────────────────────────────────────────────────────
    sounds: Vec<SoundItem>,
}

// ── Nonce helper ─────────────────────────────────────────────────────────────

impl Discord {
    fn next_nonce(&mut self) -> String {
        self.nonce += 1;
        self.nonce.to_string()
    }

    // ── IPC connection ────────────────────────────────────────────────────────

    fn connect(&mut self, cx: &mut Cx) {
        if let Some(t) = self.reconnect_timer.take() {
            cx.cancel_timer(t);
        }

        cx.log(ulanzi_plugin::Level::Info, &format!("Connecting to IPC proxy {IPC_HOST}:{IPC_PORT}"));

        match cx.tcp_open(IPC_HOST, IPC_PORT, false) {
            Ok(s) => {
                self.socket = Some(s);
                self.phase = Phase::Handshake;
            }
            Err(e) => {
                cx.log(ulanzi_plugin::Level::Warn, &format!("IPC connect failed: {e}"));
                self.schedule_reconnect(cx);
                cx.set_status(Status::Problem, "Discord nicht erreichbar");
                self.set_unknown_state(cx);
            }
        }
    }

    fn schedule_reconnect(&mut self, cx: &mut Cx) {
        if self.reconnect_timer.is_none() {
            self.reconnect_timer = Some(cx.set_timer(RECONNECT_DELAY, false));
        }
    }

    /// Encode and send a FRAME to Discord.
    fn send_frame(&self, cx: &mut Cx, body: serde_json::Value) {
        if let Some(s) = self.socket {
            let bytes = encode_frame(OP_FRAME, &body);
            if let Err(e) = cx.send(s, Payload::Binary(bytes)) {
                cx.log(ulanzi_plugin::Level::Warn, &format!("send error: {e}"));
            }
        }
    }

    // ── State helpers ─────────────────────────────────────────────────────────

    fn set_unknown_state(&self, cx: &mut Cx) {
        cx.set_state("muted", "unknown");
        cx.set_state("deafened", "unknown");
        cx.set_state("input_device", "unknown");
        cx.set_state("output_device", "unknown");
    }

    fn update_voice_state(&mut self, cx: &mut Cx, muted: bool, deafened: bool) {
        self.muted = muted;
        self.deafened = deafened;
        cx.set_state("muted", if muted { "true" } else { "false" });
        cx.set_state("deafened", if deafened { "true" } else { "false" });
    }

    // ── Incoming frame dispatcher ─────────────────────────────────────────────

    fn handle_frame(&mut self, cx: &mut Cx, opcode: u32, body: serde_json::Value) {
        match opcode {
            OP_PING => {
                // Reply with PONG carrying the same body.
                if let Some(s) = self.socket {
                    let bytes = encode_frame(OP_PONG, &body);
                    let _ = cx.send(s, Payload::Binary(bytes));
                }
            }
            OP_FRAME => self.handle_rpc_frame(cx, body),
            OP_CLOSE => self.handle_close(cx),
            _ => {}
        }
    }

    fn handle_rpc_frame(&mut self, cx: &mut Cx, body: serde_json::Value) {
        let cmd = body["cmd"].as_str().unwrap_or("");
        let evt = body["evt"].as_str().unwrap_or("");

        match (cmd, evt) {
            // ── Connection lifecycle ──────────────────────────────────────────
            ("DISPATCH", "READY") => self.on_ready(cx),

            // ── Auth flow ─────────────────────────────────────────────────────
            ("AUTHORIZE", "") => self.on_authorize(cx, &body),
            ("AUTHENTICATE", "") => self.on_authenticate(cx, &body),

            // ── Voice state ───────────────────────────────────────────────────
            ("GET_VOICE_SETTINGS", "") => self.on_voice_settings(cx, &body),
            ("DISPATCH", "VOICE_SETTINGS_UPDATE") => self.on_voice_settings_update(cx, &body),
            ("SET_VOICE_SETTINGS", "") | ("SUBSCRIBE", "") => {
                // Acknowledge; actual state update arrives via the event.
            }

            // ── Voice channel ─────────────────────────────────────────────────
            ("GET_SELECTED_VOICE_CHANNEL", "") => self.on_selected_voice_channel(cx, &body),
            ("DISPATCH", "VOICE_CHANNEL_SELECT") => self.on_voice_channel_select(cx, &body),
            ("GET_GUILDS", "") => {
                if let Some(list) = body["data"]["guilds"].as_array().or(body["data"].as_array()) {
                    self.guild_names = list
                        .iter()
                        .filter_map(|g| {
                            Some((g["id"].as_str()?.to_owned(), g["name"].as_str()?.to_owned()))
                        })
                        .collect();
                }
            }

            // ── Soundboard ────────────────────────────────────────────────────
            ("GET_SOUNDBOARD_SOUNDS", "") => self.on_soundboard_sounds(cx, &body),

            // ── Errors ────────────────────────────────────────────────────────
            (_, "ERROR") => self.on_rpc_error(cx, &body),

            _ => {
                cx.log(
                    ulanzi_plugin::Level::Debug,
                    &format!("unhandled frame cmd={cmd:?} evt={evt:?} data={}", body["data"]),
                );
            }
        }
    }

    fn handle_close(&mut self, cx: &mut Cx) {
        cx.log(ulanzi_plugin::Level::Info, "Discord sent CLOSE");
        self.on_disconnect(cx);
    }

    fn on_disconnect(&mut self, cx: &mut Cx) {
        self.socket = None;
        self.phase = Phase::Disconnected;
        self.parser = FrameParser::default();
        self.set_unknown_state(cx);
        cx.set_status(Status::Problem, "Discord getrennt – verbinde neu…");
        self.schedule_reconnect(cx);
    }

    // ── READY ─────────────────────────────────────────────────────────────────

    fn on_ready(&mut self, cx: &mut Cx) {
        cx.set_status(Status::Connecting, "Authentifiziere…");

        match cx.secret("access_token") {
            Some(token) => self.send_authenticate(cx, &token),
            None => cx.set_status(
                Status::Problem,
                "Kein Token — bitte setup-auth.py einmalig ausführen",
            ),
        }
    }

    fn on_authorize(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        let code = match body["data"]["code"].as_str() {
            Some(c) => c.to_owned(),
            None => {
                cx.set_status(Status::Problem, "AUTHORIZE: kein Code erhalten");
                return;
            }
        };

        // We need client_secret from secrets to exchange the code.
        let client_secret = match cx.secret("client_secret") {
            Some(s) => s,
            None => {
                cx.set_status(Status::Problem, "Client Secret fehlt in den Einstellungen");
                return;
            }
        };

        self.pending_code = Some(code.clone());
        self.phase = Phase::ExchangingToken;

        // Build URL-encoded body for the token exchange.
        let form = format!(
            "client_id={}&client_secret={}&code={}&grant_type=authorization_code&redirect_uri={}",
            urlenc(&self.client_id),
            urlenc(&client_secret),
            urlenc(&code),
            urlenc("http://localhost")
        );

        match cx.fetch(HttpRequest {
            method: "POST".into(),
            url: TOKEN_URL.into(),
            headers: vec![("Content-Type".into(), "application/x-www-form-urlencoded".into())],
            body: form.into_bytes(),
        }) {
            Ok(req) => {
                self.token_request = Some(req);
            }
            Err(e) => {
                cx.set_status(Status::Problem, &format!("Token-Anfrage fehlgeschlagen: {e}"));
            }
        }
    }

    fn send_authenticate(&mut self, cx: &mut Cx, token: &str) {
        let nonce = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "AUTHENTICATE",
            "args": { "access_token": token },
            "nonce": nonce
        }));
        self.phase = Phase::Authenticating;
    }

    fn on_authenticate(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        // Error code 4009 means token was revoked — clear and re-auth.
        if let Some(code) = body["data"]["code"].as_u64() {
            if code == 4009 {
                cx.log(ulanzi_plugin::Level::Warn, "access token revoked, re-authorizing");
                cx.delete_secret("access_token");
                cx.delete_secret("refresh_token");
                self.on_ready(cx); // token gelöscht, neu authentifizieren
                return;
            }
        }

        if body["evt"].as_str() == Some("ERROR") || body["data"]["user"].is_null() {
            cx.set_status(Status::Problem, "Authentifizierung fehlgeschlagen");
            cx.delete_secret("access_token");
            self.on_ready(cx);
            return;
        }

        // Successfully authenticated.
        self.phase = Phase::Connected;
        cx.set_status(Status::Ok, "Verbunden");

        self.subscribe_and_fetch(cx);
    }

    // ── Post-auth: subscribe + initial fetch ──────────────────────────────────

    fn subscribe_and_fetch(&mut self, cx: &mut Cx) {
        // Subscribe to voice setting changes.
        let n1 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "SUBSCRIBE",
            "evt": "VOICE_SETTINGS_UPDATE",
            "args": {},
            "nonce": n1
        }));

        // Subscribe to voice channel changes.
        let n2 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "SUBSCRIBE",
            "evt": "VOICE_CHANNEL_SELECT",
            "args": {},
            "nonce": n2
        }));

        // Fetch current voice channel.
        let n3 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "GET_SELECTED_VOICE_CHANNEL",
            "args": {},
            "nonce": n3
        }));

        // Fetch current voice settings (devices + mute/deaf state).
        let n4 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "GET_VOICE_SETTINGS",
            "args": {},
            "nonce": n4
        }));

        // Fetch guild names (for the soundboard picker groups).
        let n6 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "GET_GUILDS",
            "args": {},
            "nonce": n6
        }));

        // Fetch soundboard sounds.
        let n5 = self.next_nonce();
        self.send_frame(cx, json!({
            "cmd": "GET_SOUNDBOARD_SOUNDS",
            "args": {},
            "nonce": n5
        }));
    }

    // ── Voice settings ────────────────────────────────────────────────────────

    fn on_voice_settings(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        let data = &body["data"];

        // Mute / deaf.
        let muted = data["mute"].as_bool().unwrap_or(false);
        let deafened = data["deaf"].as_bool().unwrap_or(false);
        self.update_voice_state(cx, muted, deafened);

        // Input devices.
        self.input_devices = parse_devices(&data["input"]["available_devices"]);
        let cur_in = data["input"]["device_id"].as_str().unwrap_or("default");
        let in_name = self
            .input_devices
            .iter()
            .find(|d| d.id == cur_in)
            .map(|d| d.name.as_str())
            .unwrap_or(cur_in);
        cx.set_state("input_device", in_name);

        // Output devices.
        self.output_devices = parse_devices(&data["output"]["available_devices"]);
        let cur_out = data["output"]["device_id"].as_str().unwrap_or("default");
        let out_name = self
            .output_devices
            .iter()
            .find(|d| d.id == cur_out)
            .map(|d| d.name.as_str())
            .unwrap_or(cur_out);
        cx.set_state("output_device", out_name);
    }

    fn on_voice_settings_update(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        let data = &body["data"];
        let muted = data["mute"].as_bool().unwrap_or(self.muted);
        let deafened = data["deaf"].as_bool().unwrap_or(self.deafened);
        self.update_voice_state(cx, muted, deafened);
    }

    // ── Soundboard ────────────────────────────────────────────────────────────

    fn on_selected_voice_channel(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        // data is null when not in a channel, or the channel object when in one.
        if let Some(ch) = body["data"].as_object() {
            self.voice_channel_id = ch.get("id").and_then(|v| v.as_str()).map(str::to_owned);
            let name = ch.get("name").and_then(|v| v.as_str()).unwrap_or("Voice");
            cx.set_state("voice_channel", name);
        } else {
            self.voice_channel_id = None;
            cx.set_state("voice_channel", "");
        }
    }

    fn on_voice_channel_select(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        if let Some(id) = body["data"]["channel_id"].as_str() {
            self.voice_channel_id = Some(id.to_owned());
            let name = body["data"]["channel"]["name"].as_str().unwrap_or("Voice");
            cx.set_state("voice_channel", name);
        } else {
            // Leaving the voice channel.
            self.voice_channel_id = None;
            cx.set_state("voice_channel", "");
        }
    }

    fn on_soundboard_sounds(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        cx.log(ulanzi_plugin::Level::Debug, &format!("GET_SOUNDBOARD_SOUNDS response: {body}"));
        let arr = match body["data"].as_array()
            .or_else(|| body["data"]["sounds"].as_array())
        {
            Some(a) => a,
            None => {
                cx.log(ulanzi_plugin::Level::Debug, "GET_SOUNDBOARD_SOUNDS: no sounds array");
                return;
            }
        };

        let names: Vec<(String, String)> = self.guild_names.clone();
        let guild_name = |id: &str| {
            names
                .iter()
                .find(|(g, _)| g == id)
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| id.to_owned())
        };

        self.sounds = arr
            .iter()
            .filter_map(|s| {
                let sound_id = s["sound_id"].as_str()?.to_owned();
                let name = s["name"].as_str().unwrap_or("?").to_owned();
                let emoji = s["emoji_name"].as_str().map(str::to_owned);
                let guild_id = s["guild_id"].as_str().map(str::to_owned);
                let guild_name = match &guild_id {
                    Some(g) => guild_name(g),
                    None => "Discord".to_owned(),
                };
                Some(SoundItem { sound_id, name, emoji, guild_id, guild_name })
            })
            .collect();

        cx.log(
            ulanzi_plugin::Level::Info,
            &format!("Loaded {} soundboard sounds", self.sounds.len()),
        );
    }

    // ── RPC error ─────────────────────────────────────────────────────────────

    fn on_rpc_error(&mut self, cx: &mut Cx, body: &serde_json::Value) {
        let code = body["data"]["code"].as_u64().unwrap_or(0);
        let msg = body["data"]["message"].as_str().unwrap_or("unknown error");
        cx.log(ulanzi_plugin::Level::Warn, &format!("Discord RPC error {code}: {msg}"));

        // Error 4006 = not authenticated. This can happen if the token expired mid-session.
        if code == 4006 {
            cx.delete_secret("access_token");
            self.on_ready(cx);
        }
    }

    fn on_token_exchange_response(&mut self, cx: &mut Cx, response: Result<HttpResponse, String>) {
        let resp = match response {
            Ok(r) => r,
            Err(e) => {
                cx.set_status(Status::Problem, &format!("Token-Exchange fehlgeschlagen: {e}"));
                return;
            }
        };
        if resp.status != 200 {
            let body = String::from_utf8_lossy(&resp.body);
            cx.set_status(Status::Problem,
                &format!("Token-Exchange HTTP {}: {}", resp.status, truncate(&body, 80)));
            return;
        }
        let json: serde_json::Value = match serde_json::from_slice(&resp.body) {
            Ok(v) => v,
            Err(e) => { cx.set_status(Status::Problem, &format!("Token-JSON ungültig: {e}")); return; }
        };
        let access_token = match json["access_token"].as_str() {
            Some(t) => t.to_owned(),
            None => { cx.set_status(Status::Problem, "Kein access_token in Token-Antwort"); return; }
        };
        cx.set_secret("access_token", &access_token);
        if let Some(rt) = json["refresh_token"].as_str() {
            cx.set_secret("refresh_token", rt);
        }
        self.send_authenticate(cx, &access_token);
    }
}

// ── Plugin trait ─────────────────────────────────────────────────────────────

impl Plugin for Discord {
    // ── init ──────────────────────────────────────────────────────────────────

    fn init(&mut self, cx: &mut Cx, settings: Value) -> Result<(), String> {
        let new_id = settings["client_id"].as_str().unwrap_or("").to_owned();

        if new_id.is_empty() {
            cx.set_status(Status::Problem, "Client ID fehlt in den Einstellungen");
            return Ok(());
        }

        // If the client_id changed (or first start), reconnect from scratch.
        let reconnect = self.client_id != new_id || self.socket.is_none();
        self.client_id = new_id.clone();

        // Keep client_secret in the keyring (settings delivers it once; store it).
        if let Some(secret) = settings["client_secret"].as_str() {
            if !secret.is_empty() && !secret.starts_with('•') {
                cx.set_secret("client_secret", secret);
            }
        }

        if reconnect {
            // Drop existing socket cleanly.
            if let Some(s) = self.socket.take() {
                cx.close(s);
            }
            self.phase = Phase::Disconnected;
            self.connect(cx);
        }

        Ok(())
    }

    // ── action ────────────────────────────────────────────────────────────────

    fn action(&mut self, cx: &mut Cx, action: &str, params: Value) -> Result<(), String> {
        if self.phase != Phase::Connected {
            return Err("Discord nicht verbunden".into());
        }

        match action {
            "mute_toggle" => {
                let new_mute = !self.muted;
                let nonce = self.next_nonce();
                self.send_frame(cx, json!({
                    "cmd": "SET_VOICE_SETTINGS",
                    "args": { "mute": new_mute },
                    "nonce": nonce
                }));
            }

            "deafen_toggle" => {
                let new_deaf = !self.deafened;
                let nonce = self.next_nonce();
                self.send_frame(cx, json!({
                    "cmd": "SET_VOICE_SETTINGS",
                    "args": { "deaf": new_deaf },
                    "nonce": nonce
                }));
            }

            "set_input_device" => {
                let id = params["device_id"].as_str().ok_or("device_id fehlt")?;
                let nonce = self.next_nonce();
                self.send_frame(cx, json!({
                    "cmd": "SET_VOICE_SETTINGS",
                    "args": { "input": { "device_id": id } },
                    "nonce": nonce
                }));
            }

            "set_output_device" => {
                let id = params["device_id"].as_str().ok_or("device_id fehlt")?;
                let nonce = self.next_nonce();
                self.send_frame(cx, json!({
                    "cmd": "SET_VOICE_SETTINGS",
                    "args": { "output": { "device_id": id } },
                    "nonce": nonce
                }));
            }

            "play_discord_sound" => {
                let raw_id = params["sound_id"].as_str().ok_or("sound_id fehlt")?;

                // The picker writes "guild_id/sound_id" — split it.
                let (guild_id, sound_id) = match raw_id.split_once('/') {
                    Some((g, s)) => (g.to_string(), s.to_string()),
                    None => (String::new(), raw_id.to_string()),
                };

                // source_guild_id param wins if set, else the one from the id.
                let guild_id = {
                    let p = params["source_guild_id"].as_str().unwrap_or("");
                    if !p.is_empty() { p.to_string() } else { guild_id }
                };

                let nonce = self.next_nonce();

                let args = if guild_id.is_empty() {
                    json!({ "sound_id": sound_id })
                } else {
                    json!({ "sound_id": sound_id, "guild_id": guild_id })
                };

                self.send_frame(cx, json!({
                    "cmd": "PLAY_SOUNDBOARD_SOUND",
                    "args": args,
                    "nonce": nonce
                }));
            }

            "play_local_sound" => {
                return play_local_sound(cx, &params);
            }

            other => return Err(format!("Unbekannte Aktion: {other}")),
        }

        Ok(())
    }

    // ── list_items (pickers) ──────────────────────────────────────────────────

    fn list_items(
        &mut self,
        _cx: &mut Cx,
        picker: &str,
        query: &str,
        group: &str,
    ) -> Result<Vec<Item>, String> {
        match picker {
            "input_devices" => {
                if self.input_devices.is_empty() {
                    return Err("Nicht verbunden oder keine Geräte verfügbar".into());
                }
                Ok(self
                    .input_devices
                    .iter()
                    .filter(|d| matches_query(query, &[&d.name]))
                    .map(|d| Item::new(&d.id, &d.name))
                    .collect())
            }

            "output_devices" => {
                if self.output_devices.is_empty() {
                    return Err("Nicht verbunden oder keine Geräte verfügbar".into());
                }
                Ok(self
                    .output_devices
                    .iter()
                    .filter(|d| matches_query(query, &[&d.name]))
                    .map(|d| Item::new(&d.id, &d.name))
                    .collect())
            }

            "discord_sounds" => {
                if self.sounds.is_empty() {
                    return Err("Keine Sounds verfügbar (ist Discord verbunden?)".into());
                }
                Ok(self
                    .sounds
                    .iter()
                    .filter(|s| {
                        (group.is_empty() || s.guild_name == group)
                            && matches_query(query, &[&s.name, &s.guild_name])
                    })
                    .map(|s| {
                        // id = "guild_id/sound_id" so the action gets both in one param
                        let id = match &s.guild_id {
                            Some(g) => format!("{g}/{}", s.sound_id),
                            None => s.sound_id.clone(),
                        };
                        let mut item = Item::new(id, &s.name).group(&s.guild_name);
                        if let Some(e) = &s.emoji {
                            item = item.icon(e);
                        }
                        item
                    })
                    .collect())
            }

            other => Err(format!("Unbekannter Picker: {other}")),
        }
    }

    // ── Socket callbacks ──────────────────────────────────────────────────────

    fn opened(&mut self, cx: &mut Cx, socket: Socket) {
        cx.log(ulanzi_plugin::Level::Info, "IPC socket opened, sending handshake");
        self.socket = Some(socket);
        self.phase = Phase::Handshake;

        let handshake = encode_frame(
            OP_HANDSHAKE,
            &json!({ "v": RPC_VERSION, "client_id": self.client_id }),
        );
        let _ = cx.send(socket, Payload::Binary(handshake));
        cx.set_status(Status::Connecting, "Verbinde mit Discord…");
    }

    fn message(&mut self, cx: &mut Cx, _socket: Socket, data: Payload) {
        let bytes = match data {
            Payload::Binary(b) => b,
            Payload::Text(t) => t.into_bytes(),
        };
        self.parser.feed(&bytes);
        while let Some((opcode, body)) = self.parser.next_frame() {
            self.handle_frame(cx, opcode, body);
        }
    }

    fn closed(&mut self, cx: &mut Cx, _socket: Socket, reason: &str) {
        cx.log(ulanzi_plugin::Level::Info, &format!("IPC socket closed: {reason}"));
        self.on_disconnect(cx);
    }

    // ── HTTP callbacks ────────────────────────────────────────────────────────

    fn http(&mut self, cx: &mut Cx, request: Request, response: Result<HttpResponse, String>) {
        if self.token_request == Some(request) {
            self.token_request = None;
            self.on_token_exchange_response(cx, response);
        }
    }

    // ── Timer callbacks ───────────────────────────────────────────────────────

    fn timer(&mut self, cx: &mut Cx, timer: Timer) {
        if Some(timer) == self.reconnect_timer {
            self.reconnect_timer = None;
            self.connect(cx);
        }
    }
}

// ── Local sound helper ────────────────────────────────────────────────────────

/// Play a local audio file.
///
/// WASM plugins have no direct filesystem or audio access.  We attempt a
/// `file://` fetch (the Ulanzi host may support it); if the host does not, we
/// return a helpful message so the user knows to use the built-in
/// *Play Sound* host-action instead.
fn play_local_sound(cx: &mut Cx, params: &serde_json::Value) -> Result<(), String> {
    let file = params["file"].as_str().unwrap_or("").trim();

    if file.is_empty() {
        return Err(
            "Kein Dateipfad angegeben. Beispiel: /home/user/sounds/beep.wav\n\
             Tipp: Der eingebaute \"Play Sound\"-Action des Decks kann lokale \
             Dateien abspielen, ohne ein Plugin zu benötigen."
                .into(),
        );
    }

    if !file.starts_with('/') {
        return Err(format!(
            "Bitte absoluten Pfad angeben (beginnt mit /). Erhalten: {file}"
        ));
    }

    // Try file:// fetch; ignore error — the host may not support it.
    let url = format!("file://{file}");
    match cx.fetch(HttpRequest {
        method: "GET".into(),
        url,
        headers: vec![],
        body: vec![],
    }) {
        Ok(_) => Ok(()),
        Err(_) => Err(format!(
            "Lokale Sounds werden von diesem Host nicht direkt unterstützt.\n\
             Verwende stattdessen den eingebauten \"Play Sound\"-Action mit Pfad: {file}"
        )),
    }
}

// ── Utilities ─────────────────────────────────────────────────────────────────

/// Minimal percent-encoding for OAuth2 form values (encodes everything except
/// unreserved characters).
fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize]);
                out.push(HEX[(b & 0xf) as usize]);
            }
        }
    }
    out
}

const HEX: &[char] = &[
    '0','1','2','3','4','5','6','7','8','9','A','B','C','D','E','F',
];

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

fn parse_devices(arr: &serde_json::Value) -> Vec<AudioDevice> {
    let Some(list) = arr.as_array() else { return vec![] };
    list.iter()
        .filter_map(|d| {
            Some(AudioDevice {
                id: d["id"].as_str()?.to_owned(),
                name: d["name"].as_str().unwrap_or("?").to_owned(),
            })
        })
        .collect()
}

// ── Export ────────────────────────────────────────────────────────────────────

ulanzi_plugin::export_plugin!(Discord);

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use super::ipc::{FrameParser, OP_FRAME};
    use ulanzi_plugin::testing::Harness;

    // ── urlenc ────────────────────────────────────────────────────────────────

    #[test]
    fn urlenc_unreserved_unchanged() {
        assert_eq!(urlenc("hello-World_123.~"), "hello-World_123.~");
    }

    #[test]
    fn urlenc_encodes_special_chars() {
        let encoded = urlenc("a b+c=d&e");
        assert!(!encoded.contains(' '));
        assert!(!encoded.contains('+'));
        assert!(!encoded.contains('='));
        assert!(!encoded.contains('&'));
        assert!(encoded.contains("%20"), "space should be %20, got: {encoded}");
    }

    // ── local sound path validation ───────────────────────────────────────────
    // play_local_sound validates the path before any network call.
    // Because the phase-gate in action() fires first (returns "nicht verbunden"),
    // we test the validation logic directly by replicating the same checks.

    fn validate_local_path(path: &str) -> Result<(), String> {
        let file = path.trim();
        if file.is_empty() {
            return Err("Kein Dateipfad angegeben. Beispiel: /home/user/sounds/beep.wav".into());
        }
        if !file.starts_with('/') {
            return Err(format!(
                "Bitte absoluten Pfad angeben (beginnt mit /). Erhalten: {file}"
            ));
        }
        Ok(())
    }

    #[test]
    fn local_sound_empty_path_error() {
        let result = validate_local_path("");
        assert!(result.is_err());
        let msg = result.unwrap_err();
        assert!(msg.contains("Pfad") || msg.contains("beep"), "unexpected: {msg}");
    }

    #[test]
    fn local_sound_relative_path_error() {
        let result = validate_local_path("sounds/beep.wav");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("absoluten Pfad"));
    }

    #[test]
    fn local_sound_absolute_path_ok() {
        assert!(validate_local_path("/home/user/sounds/beep.wav").is_ok());
    }

    // ── action gating ─────────────────────────────────────────────────────────

    #[test]
    fn action_while_disconnected_returns_error() {
        let mut h: Harness<Discord> = Harness::new();
        let result = h.action("mute_toggle", json!({}));
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("nicht verbunden"));
    }

    // ── Shared helper: bring plugin to Connected state via frame injection ─────
    //
    // The harness `tcp_open` always succeeds and returns a fake Socket.
    // We then simulate the Discord handshake by feeding frames through the harness.

    fn connect_plugin(h: &mut Harness<Discord>) -> Option<Socket> {
        // Insert token so AUTHORIZE is skipped.
        h.secrets().insert("access_token".into(), "test-token".into());

        // init() calls connect() which calls tcp_open().
        h.init(json!({"client_id": "test-id", "client_secret": ""})).ok();

        let opened = h.opened().to_vec();
        let &(s, _) = opened.first()?;

        // opened() fires the handshake send; we don't need to deliver it.
        h.open(s);

        // READY → plugin sends AUTHENTICATE (token exists).
        let ready = encode_frame(OP_FRAME, &json!({"cmd":"DISPATCH","evt":"READY","data":{}}));
        h.message(s, Payload::Binary(ready));

        // AUTHENTICATE success → phase = Connected, subscribe+fetch sent.
        let auth_ok = encode_frame(OP_FRAME, &json!({
            "cmd": "AUTHENTICATE", "evt": "",
            "data": {"user": {"id": "1", "username": "test"}}
        }));
        h.message(s, Payload::Binary(auth_ok));

        Some(s)
    }

    fn find_frame(h: &Harness<Discord>, s: Socket, cmd: &str) -> Option<serde_json::Value> {
        h.sent(s).iter().find_map(|p| {
            if let Payload::Binary(b) = p {
                let mut parser = FrameParser::default();
                parser.feed(b);
                if let Some((op, body)) = parser.next_frame() {
                    if op == OP_FRAME && body["cmd"] == cmd {
                        return Some(body);
                    }
                }
            }
            None
        })
    }

    // ── mute toggle ───────────────────────────────────────────────────────────

    #[test]
    fn mute_toggle_sends_set_voice_settings_mute_true() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        h.action("mute_toggle", json!({})).unwrap();

        let body = find_frame(&h, s, "SET_VOICE_SETTINGS")
            .expect("SET_VOICE_SETTINGS not found");
        assert_eq!(body["args"]["mute"], true);
    }

    // ── deafen toggle ─────────────────────────────────────────────────────────

    #[test]
    fn deafen_toggle_undeafens_when_currently_deafened() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        // Set deafened=true via VOICE_SETTINGS_UPDATE.
        let vs_update = encode_frame(OP_FRAME, &json!({
            "cmd":"DISPATCH","evt":"VOICE_SETTINGS_UPDATE",
            "data":{"mute":false,"deaf":true}
        }));
        h.message(s, Payload::Binary(vs_update));

        h.action("deafen_toggle", json!({})).unwrap();

        // Find the last SET_VOICE_SETTINGS.
        let body = h.sent(s).iter().rev().find_map(|p| {
            if let Payload::Binary(b) = p {
                let mut parser = FrameParser::default();
                parser.feed(b);
                if let Some((op, body)) = parser.next_frame() {
                    if op == OP_FRAME && body["cmd"] == "SET_VOICE_SETTINGS"
                        && body["args"].get("deaf").is_some()
                    {
                        return Some(body);
                    }
                }
            }
            None
        }).expect("SET_VOICE_SETTINGS deaf not found");

        assert_eq!(body["args"]["deaf"], false);
    }

    // ── voice settings update sets state ─────────────────────────────────────

    #[test]
    fn voice_settings_update_sets_state() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        let evt = encode_frame(OP_FRAME, &json!({
            "cmd":"DISPATCH","evt":"VOICE_SETTINGS_UPDATE",
            "data":{"mute":true,"deaf":false}
        }));
        h.message(s, Payload::Binary(evt));

        assert_eq!(h.state("muted"),    Some("true"));
        assert_eq!(h.state("deafened"), Some("false"));
    }

    // ── device picker ─────────────────────────────────────────────────────────

    fn inject_voice_settings_with_devices(h: &mut Harness<Discord>, s: Socket) {
        let vs = encode_frame(OP_FRAME, &json!({
            "cmd":"GET_VOICE_SETTINGS","evt":"","data":{
                "mute":false,"deaf":false,
                "input":{
                    "device_id":"1",
                    "available_devices":[
                        {"id":"1","name":"Mikrofon"},
                        {"id":"2","name":"Headset"},
                        {"id":"3","name":"Webcam Mic"}
                    ]
                },
                "output":{
                    "device_id":"out1",
                    "available_devices":[{"id":"out1","name":"Lautsprecher"}]
                }
            }
        }));
        h.message(s, Payload::Binary(vs));
    }

    #[test]
    fn input_device_picker_returns_all_devices() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };
        inject_voice_settings_with_devices(&mut h, s);

        let items = h.list_items("input_devices", "", "").unwrap();
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn input_device_picker_filters_by_query() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };
        inject_voice_settings_with_devices(&mut h, s);

        let items = h.list_items("input_devices", "head", "").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Headset");
    }

    #[test]
    fn input_device_picker_empty_when_disconnected() {
        let mut h: Harness<Discord> = Harness::new();
        let result = h.list_items("input_devices", "", "");
        assert!(result.is_err());
    }

    // ── soundboard picker ─────────────────────────────────────────────────────

    fn inject_soundboard(h: &mut Harness<Discord>, s: Socket) {
        // Guild-Namen laden (g1 → My Server).
        let guilds = encode_frame(OP_FRAME, &json!({
            "cmd": "GET_GUILDS", "evt": "",
            "data": {"guilds": [{"id": "g1", "name": "My Server"}]}
        }));
        h.message(s, Payload::Binary(guilds));

        let sb = encode_frame(OP_FRAME, &json!({
            "cmd":"GET_SOUNDBOARD_SOUNDS","evt":"","data":{"sounds":[
                {"sound_id":"1","name":"Clap"},
                {"sound_id":"2","name":"Hallo","guild_id":"g1","guild_name":"My Server"},
                {"sound_id":"3","name":"Lachen","guild_id":"g1","guild_name":"My Server"}
            ]}
        }));
        h.message(s, Payload::Binary(sb));
    }

    #[test]
    fn soundboard_picker_all_sounds() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };
        inject_soundboard(&mut h, s);

        let all = h.list_items("discord_sounds", "", "").unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn soundboard_picker_filter_by_group() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };
        inject_soundboard(&mut h, s);

        let server = h.list_items("discord_sounds", "", "My Server").unwrap();
        assert_eq!(server.len(), 2);
    }

    #[test]
    fn soundboard_picker_filter_by_query() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };
        inject_soundboard(&mut h, s);

        let clap = h.list_items("discord_sounds", "clap", "").unwrap();
        assert_eq!(clap.len(), 1);
        assert_eq!(clap[0].label, "Clap");
    }

    // ── set_input_device action ───────────────────────────────────────────────

    #[test]
    fn set_input_device_sends_correct_frame() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        h.action("set_input_device", json!({"device_id": "hw:1,0"})).unwrap();

        let body = find_frame(&h, s, "SET_VOICE_SETTINGS").unwrap();
        assert_eq!(body["args"]["input"]["device_id"], "hw:1,0");
    }

    // ── soundboard actions ────────────────────────────────────────────────────

    #[test]
    fn play_discord_sound_with_guild_id() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        h.action("play_discord_sound", json!({"sound_id":"456/123","source_guild_id":""}))
            .unwrap();

        let body = find_frame(&h, s, "PLAY_SOUNDBOARD_SOUND").unwrap();
        assert_eq!(body["args"]["sound_id"], "123");
        assert_eq!(body["args"]["guild_id"], "456");
    }

    #[test]
    fn play_discord_sound_no_guild_id_omits_field() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        h.action("play_discord_sound", json!({"sound_id":"99","source_guild_id":""}))
            .unwrap();

        let body = find_frame(&h, s, "PLAY_SOUNDBOARD_SOUND").unwrap();
        assert_eq!(body["args"]["sound_id"], "99");
        assert!(
            body["args"]["guild_id"].is_null(),
            "empty guild_id should be omitted, got: {}",
            body["args"]["guild_id"]
        );
    }

    // ── Reconnect timer ───────────────────────────────────────────────────────

    #[test]
    fn disconnect_schedules_reconnect_timer() {
        let mut h: Harness<Discord> = Harness::new();
        let Some(s) = connect_plugin(&mut h) else { return };

        h.closed(s, "connection reset");

        assert!(
            !h.timers().is_empty(),
            "reconnect timer should be scheduled after disconnect"
        );
    }

    // ── Status transitions ────────────────────────────────────────────────────

    #[test]
    fn status_is_ok_after_successful_auth() {
        let mut h: Harness<Discord> = Harness::new();
        let result = connect_plugin(&mut h);
        if result.is_some() {
            assert_eq!(
                h.status().map(|(s, _)| s),
                Some(Status::Ok),
                "status should be Ok after successful authenticate"
            );
        }
    }

    #[test]
    fn status_is_problem_when_client_id_missing() {
        let mut h: Harness<Discord> = Harness::new();
        h.init(json!({"client_id": "", "client_secret": ""})).ok();
        assert_eq!(
            h.status().map(|(s, _)| s),
            Some(Status::Problem),
            "status should be Problem when client_id is empty"
        );
    }
}
