//! **Play with N clients**: trying an online game in the editor, the way
//! Godot's "Run Multiple Instances" and Unity's Multiplayer Play Mode do.
//!
//! With a client count above zero, Play starts the game already hosting on
//! a free UDP port of this machine (scripts see `net.is_server()` and an
//! online status in `on_start`, so a Multiplayer menu skips itself), then
//! starts that many clients joined to it over loopback:
//!
//! * **headless clients** run inside the editor, stepped with the game, so
//!   a test (or the `play.clients` RPC) can look at what each one sees;
//!   they need nothing besides the editor and run the scene being played,
//!   unsaved edits included;
//! * **client windows** are `ember-player --join` processes, each a real
//!   window with its own input, for trying the game the way players will.
//!   They load the project from disk, so they play the saved scene (the
//!   host's scene is followed by path).
//!
//! An optional bad network (loss, latency, jitter) applies to every
//! session of the play session, the host's included, to see how the game
//! feels on a poor connection. Stopping Play ends every client.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::net::{self, LinkConditions};
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Most clients the editor starts with a play session.
pub const MAX_PLAY_CLIENTS: u8 = 7;

/// How Play starts clients (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayClientSettings {
    /// How many clients join the game (0: a normal single-player Play).
    pub count: u8,
    /// Clients are `ember-player` windows instead of headless games.
    pub windows: bool,
    /// A bad network on purpose for every session (`None`: clean).
    pub conditions: Option<LinkConditions>,
}

/// One client of a play session.
#[derive(Debug)]
pub enum PlayClient {
    /// A game run inside the editor.
    Headless(Box<Simulation>),
    /// An `ember-player` process.
    Window(Child),
}

impl EditorCore {
    /// How Play starts clients.
    pub fn play_clients(&self) -> PlayClientSettings {
        self.play_clients
    }

    /// Sets how many clients the next Play starts (0..=[`MAX_PLAY_CLIENTS`]),
    /// whether they are windows, and the network they play on.
    ///
    /// # Errors
    /// Too many clients, or conditions out of range (loss, duplication and
    /// reordering are fractions 0..=1; latency and jitter at most 2 s).
    pub fn set_play_clients(&mut self, settings: PlayClientSettings) -> EditorResult<()> {
        if settings.count > MAX_PLAY_CLIENTS {
            return Err(invalid(format!(
                "at most {MAX_PLAY_CLIENTS} clients (asked for {})",
                settings.count
            )));
        }
        if let Some(c) = &settings.conditions {
            let fraction = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
            if !(fraction(c.loss) && fraction(c.duplicate) && fraction(c.reorder)) {
                return Err(invalid(
                    "loss, duplicate and reorder are fractions from 0 to 1",
                ));
            }
            let limit = std::time::Duration::from_secs(2);
            if c.latency > limit || c.jitter > limit {
                return Err(invalid("latency and jitter are at most 2 seconds"));
            }
        }
        self.play_clients = settings;
        Ok(())
    }

    /// Prepares the host of a play session with clients: names the game
    /// (other games are turned away) and, with clients asked for, hosts on a
    /// free port before any script starts. Returns the port.
    pub(super) fn prepare_play_host(&mut self, sim: &mut Simulation) -> Option<u16> {
        let identity = self.manifest.data_identity();
        sim.state.net.set_game(&identity, &self.manifest.version);
        let settings = self.play_clients;
        if settings.count == 0 {
            return None;
        }
        sim.state.net.set_conditions(settings.conditions);
        match net::host(&mut sim.state, 0) {
            Ok(port) => Some(port),
            Err(e) => {
                self.log.error(
                    "editor",
                    format!("Play with clients: could not host the game ({e})"),
                );
                None
            }
        }
    }

    /// Starts the play session's clients, joined to the game hosted on
    /// `port`. A client that cannot start is reported in the console; the
    /// others still run.
    pub(super) fn start_play_clients(
        &mut self,
        port: u16,
        scene: &ember_runtime::core::scene::SceneFile,
    ) -> Vec<PlayClient> {
        let settings = self.play_clients;
        let address = format!("127.0.0.1:{port}");
        let mut clients = Vec::new();
        if settings.windows {
            if self.dirty {
                self.log.warn(
                    "editor",
                    "client windows load the saved project: save the scene to play your latest edits in them",
                );
            }
            let Some(player) = ember_runtime::export_targets::ExportTarget::host()
                .and_then(|t| ember_runtime::export_targets::find_player(t, None))
            else {
                self.log.error(
                    "editor",
                    "Play with client windows needs ember-player next to the editor (build it with `cargo build -p ember-runtime --bin ember-player`)",
                );
                return clients;
            };
            for i in 0..settings.count {
                let child = Command::new(&player)
                    .arg("--project")
                    .arg(&self.project_dir)
                    .arg("--join")
                    .arg(&address)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                match child {
                    Ok(child) => clients.push(PlayClient::Window(child)),
                    Err(e) => {
                        self.log.error(
                            "editor",
                            format!(
                                "client window {} did not start ({}): {e}",
                                i + 1,
                                player.display()
                            ),
                        );
                    }
                }
            }
        } else {
            for i in 0..settings.count {
                match self.headless_client(scene, &address) {
                    Ok(sim) => clients.push(PlayClient::Headless(Box::new(sim))),
                    Err(e) => {
                        self.log.error(
                            "editor",
                            format!("headless client {} did not start: {e}", i + 1),
                        );
                    }
                }
            }
        }
        if !clients.is_empty() {
            let kind = if settings.windows {
                "client windows"
            } else {
                "headless clients"
            };
            self.log.info(
                "editor",
                format!(
                    "hosting on port {port} with {} {kind} joined",
                    clients.len()
                ),
            );
        }
        clients
    }

    /// A silent game of the played scene, joining `address`.
    fn headless_client(
        &self,
        scene: &ember_runtime::core::scene::SceneFile,
        address: &str,
    ) -> Result<Simulation, String> {
        let assets: Arc<dyn AssetSource> = self.assets.clone();
        let mut sim = Simulation::new(scene, assets, Audio::silent(), &self.manifest.simulation)?;
        sim.set_scene_path(&self.scene_path);
        if !self.scene_path.is_empty() {
            sim.set_scene_override(&self.scene_path, scene.clone())?;
        }
        sim.state
            .net
            .set_game(&self.manifest.data_identity(), &self.manifest.version);
        sim.state.net.set_conditions(self.play_clients.conditions);
        net::join(&mut sim.state, address)?;
        sim.start();
        Ok(sim)
    }

    /// What the play session's host and clients are doing (RPC
    /// `play.clients`): `{host: {status, port, peers}, clients: [...]}` with
    /// `{index, kind: "headless", id, status, peers, networked, errors}` or
    /// `{index, kind: "window", pid, running}` per client (`[]` when not
    /// playing).
    pub fn play_clients_json(&mut self) -> Value {
        let Some(play) = &mut self.play else {
            return json!([]);
        };
        let host = &play.sim.state.net;
        let host_json = json!({
            "status": host.status(),
            "port": host.port(),
            "peers": host.peers(),
        });
        let clients: Vec<Value> = play
            .clients
            .iter_mut()
            .enumerate()
            .map(|(i, c)| match c {
                PlayClient::Headless(sim) => {
                    let net = &sim.state.net;
                    let world = &sim.state.world;
                    let networked = world
                        .entities()
                        .into_iter()
                        .filter(|&e| net.net_id(e) != 0)
                        .count();
                    let errors: Vec<String> = sim
                        .state
                        .log
                        .entries()
                        .filter(|e| e.level == ember_runtime::LogLevel::Error)
                        .map(|e| e.message.clone())
                        .collect();
                    json!({
                        "index": i,
                        "kind": "headless",
                        "id": net.id(),
                        "status": net.status(),
                        "peers": net.peers(),
                        "networked": networked,
                        "errors": errors,
                    })
                }
                PlayClient::Window(child) => json!({
                    "index": i,
                    "kind": "window",
                    "pid": child.id(),
                    "running": matches!(child.try_wait(), Ok(None)),
                }),
            })
            .collect();
        json!({ "host": host_json, "clients": clients })
    }

    /// Runs a function of a headless client's script (tests and RPC
    /// `play.client_call`): `client` is its index in `play.clients`, the
    /// entity is found by `entity_name` in that client's world.
    ///
    /// # Errors
    /// Not playing, no such headless client or entity, or the call fails.
    pub fn call_on_play_client(
        &mut self,
        client: usize,
        entity_name: &str,
        function: &str,
        args: &[spark::Value],
    ) -> EditorResult<spark::Value> {
        let sim = self.headless_client_mut(client)?;
        let id = sim.state.world.find_by_name(entity_name).ok_or_else(|| {
            invalid(format!(
                "client {client} has no entity named `{entity_name}`"
            ))
        })?;
        sim.call_script_function(id, function, args)
            .map_err(EditorError::State)
    }

    /// A headless client's game, by index.
    ///
    /// # Errors
    /// Not playing, or no headless client `client`.
    pub fn headless_client_mut(&mut self, client: usize) -> EditorResult<&mut Simulation> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        let count = play.clients.len();
        match play.clients.get_mut(client) {
            Some(PlayClient::Headless(sim)) => Ok(sim),
            Some(PlayClient::Window(_)) => Err(invalid(format!(
                "client {client} is a window: only headless clients can be inspected"
            ))),
            None => Err(invalid(format!(
                "no client {client} (the play session has {count})"
            ))),
        }
    }
}

/// Steps every headless client one frame (with the game).
pub(super) fn step_clients(clients: &mut [PlayClient], dt: f64) {
    for c in clients {
        if let PlayClient::Headless(sim) = c {
            sim.frame(dt);
        }
    }
}

impl Drop for PlayClient {
    /// A client window closes with the play session (and with the editor).
    fn drop(&mut self) {
        if let PlayClient::Window(child) = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
