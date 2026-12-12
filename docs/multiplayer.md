# Online multiplayer

Ember games can be played online by several people: one player **hosts**
(their game is the server *and* a player) and the others **join** by
address, or through a Steam lobby. It works like Godot's high-level
multiplayer and Unity's Netcode for GameObjects: every player runs the same
game with the same scripts, a **Network Sync** component says which
entities are shared, and scripts ask who owns what before acting.

* [The quick way: Create → Gameplay → Multiplayer](#the-quick-way)
* [Trying it in the editor: Play with clients](#play-with-clients)
* [How it works: authority and ownership](#authority-and-ownership)
* [Network Sync: what is replicated](#network-sync)
* [Spawning things for everyone](#spawning)
* [Messages and remote calls](#messages-and-remote-calls)
* [Hosting, joining and leaving](#hosting-and-joining)
* [Steam lobbies](#steam-lobbies)
* [Limits and protection](#limits-and-protection)
* [Shipping an online game](#shipping)

The full API is in [scripting-api.md](scripting-api.md#net-online-multiplayer).

## The quick way

1. Build a level with a floor and a **Create → Gameplay → Spawn Point**.
2. **Create → Gameplay → Multiplayer.** This adds:
   * a menu on its own screen canvas: **Host**, an address field and
     **Join**, a status line at the top of the screen and a **Leave**
     button once the game is online, run by `scripts/multiplayer.spk`;
   * `prefabs/network_player.prefab.ron`: a capsule character with a
     Character Controller, a **Network Sync** component and
     `scripts/network_player.spk`.
3. Play. **Host** starts the game; the host gets a character. Everyone who
   joins gets one too, owned by them: only their own keyboard moves it, and
   everybody sees it move.

Both scripts are ordinary, commented scripts in your project: change the
character prefab (give it your model), the port or where players appear,
or replace the menu with your own.

Your own character gets the `player` tag at start, so the follow camera,
Game Rules, enemies and the other Create → Gameplay pieces find *you*, not
another player's character.

## Play with clients

The globe button next to Play (**Play with clients**) tries an online game
without a second computer. With 1–3 clients chosen, Play:

1. hosts the game on a free UDP port of this machine *before any script
   starts* (scripts see `net.is_server()` and `net.status() == "hosting"` in
   `on_start`, so the Multiplayer menu skips itself and spawns the host's
   character);
2. starts the clients and joins them to it over loopback.

Clients are **headless** by default: complete games running inside the
editor without a window, stepped with the game (also by Step and
`play.step`). They play exactly what you are editing, unsaved changes
included. Over RPC, `play.clients`, `play.client_entities` and
`play.client_call` look inside them, so tests can drive a three-player game
frame by frame (see [rpc.md](rpc.md#online-games-in-play-mode)).

Tick **Client windows** to open each client as an `ember-player` window
instead, with its own keyboard and mouse, to play the game the way players
will. Windows load the saved project, so save first. Stopping Play closes
them.

Tick **Bad network** to play on a poor connection: 5% packet loss, 80 ms
latency with 20 ms of jitter, and some duplicated and reordered packets, on
every connection of the session.

Pausing Play stops the host (and the headless clients); client windows keep
running and give up on the host after 10 seconds.

## Authority and ownership

The host is the **authority**: it owns the scene and everything in it.
Every networked entity has an **owner**, a player id:

| Id | Who |
|---|---|
| 1 | the host |
| 2, 3, … | clients, in the order they joined (never reused in a game) |

The owner's game is the one that simulates an entity and sends its state;
everyone else shows what the owner sends. The host can give an entity to a
player, usually the character it spawns for them (`net.spawn(prefab, at,
player)`, or `e.network_owner = player` later). That player's game then
moves it immediately, without waiting for the host, and the host passes the
state on to the others.

Every peer runs every script on every entity, so a script asks before doing
what only the authority should do:

```spark
fn on_fixed_update(dt: float) {
    if not self.is_network_owner {
        return          // someone else's character: their game moves it
    }
    let x = input.axis("A", "D")
    self.walk(vec3(x, 0, 0) * 6.0, dt)
}

fn on_collision(other: entity) {
    if net.is_server() and other.has_tag("coin") {
        world.destroy(other)    // the host decides; everyone sees it go
    }
}
```

On a peer that is not its owner, a networked **Dynamic** body becomes
Kinematic, so local physics never fights the owner's state (it is restored
when the game goes offline).

Offline, everything is the player's own: `net.is_server()` and
`e.is_network_owner` are true, `net.spawn` makes a normal instance and the
send functions do nothing (they return `false`). The same scripts run a
single-player game.

## Network Sync

Add **Network Sync** (Add Component → Multiplayer) to every entity other
players must see. Scene entities and spawned prefabs both work.

| Setting | Default | |
|---|---|---|
| Transform | on | Position, rotation and scale. |
| Velocity | off | Linear and angular velocity (smoother for fast bodies; also extrapolates when an update is late). |
| Fields | — | Script variables to send, one per line (`health`, `score`, `state`). Only variables listed here are accepted from the network. |
| Interpolate | on | Others see the entity smoothly between updates, a little in the past (two send intervals plus 30 ms). Off: each update is applied as it arrives. |
| Send rate | 20 | Updates per second (1–60). |
| Despawn with owner | on | A spawned entity disappears when its owner leaves. |

State travels unreliably at the send rate (a lost update is replaced by
the next one); lower the rate of entities that change little to save
bandwidth. Scene entities are matched across machines by their
place in the scene file, so every player must have the same version of the
scene (the game version is checked when joining, see below).

## Spawning

`net.spawn(prefab, position, owner)` is the host's way to create something
for everyone: the instance appears on every peer, including players who
join later, with the given owner (1 for the host). Destroying it on the host
(`world.destroy`) removes it everywhere. Clients cannot spawn networked
entities; a client asks the host with a message or an RPC.

```spark
// On the game manager: every player who joins gets a character.
fn on_peer_joined(id: int) {
    if net.is_server() {
        net.spawn("prefabs/network_player.prefab.ron", vec3(float(id) * 2.0, 1.0, 0.0), id)
    }
}
```

`net.entity(network_id)` finds the local copy of a networked entity from its
`e.network_id`, the id that is the same on every peer.

When the host loads another scene (`scene.load`), every client loads it too;
spawned entities of the old scene go away.

## Messages and remote calls

Any value `save.set_value` can store (numbers, strings, vectors, arrays,
maps, structs, enums) can be sent:

```spark
enum Chat { Say(str), Emote(int) }

fn send_line(text: str) {
    net.broadcast(Chat.Say(text))          // everyone else, reliably
}

fn on_net_message(from: int, msg: Chat) {
    match msg {
        Say(text) => print(f"player {from}: {text}")
        Emote(n) => print(f"player {from} waves ({n})")
    }
}
```

* `net.send(peer, value)` / `net.broadcast(value)` are **reliable**: every
  message arrives once, in order, even on a lossy connection.
  `net.send_unreliable` / `net.broadcast_unreliable` may drop messages but
  never wait for a lost one (good for frequent updates where only the newest
  counts).
* A message is delivered to every script with `fn on_net_message(from: int,
  msg: T)` for its type `T`. Spark has no overloading, so a script that
  receives several kinds of messages uses one enum, as above.
* Clients' messages go through the host, which passes on those meant for
  others.

**Remote calls** run a `pub fn` of an entity's script on the other peers:

```spark
var health = 3.0

// On the character: someone hit it. Runs where the call is sent.
pub fn take_hit(damage: float, from: int) {
    if self.is_network_owner {
        health -= damage
        print(f"hit by player {from}")
    }
}

// From any script: hit `target` on the host only (it decides), or on every
// other peer.
fn hit(target: entity) {
    net.rpc_to(1, target, "take_hit", 1.0)
    net.rpc(target, "take_hit", 1.0)
}
```

The function takes the value, optionally followed by `from: int` (the
caller's id). Remote calls are reliable and only reach `pub` functions of
networked entities.

## Hosting and joining

```spark
fn start_hosting() {
    if not net.host(7777) {
        print(net.error())          // the port is taken, say
    }
}

fn join_friend() {
    // Connecting: on_connected or on_disconnected follows.
    net.join("192.168.1.20:7777")
}

fn quit_online() {
    net.leave()                     // the host leaving ends the game for everyone
}
```

| Hook | When |
|---|---|
| `fn on_peer_joined(id: int)` | A player joined (on the host and on every client). |
| `fn on_peer_left(id: int)` | A player left, timed out or was kicked. |
| `fn on_connected()` | This client joined the game (`net.id()` is now its id). |
| `fn on_disconnected(reason: str)` | This client was refused, kicked, timed out, or the host left. |

When joining, the host checks that the player runs the same game and the
same version (the project's identifier, or its name, and **Project Settings
→ Version**); a different game, a different version or a full game is
refused with a reason (`on_disconnected`). `net.set_max_players(n)` sets
the most players (the host included, 2–64, default 8). The host can
`net.kick(id, reason)`.

Exported games also take the address on the command line:
`ember-player --host 7777` starts hosting before the first frame (`--host 0`
picks a free port) and `ember-player --join 203.0.113.7:7777` joins, so a
game can be started straight into an online session (the editor's client
windows are started this way).

An online game never pauses: the built-in pause menu opens over the running
game, and the game keeps running in the background.

## Steam lobbies

Games sold on Steam can skip addresses and ports entirely. `net.host_steam(n)`
opens a friends-only lobby for `n` players and listens on Steam's P2P
network; friends see "Join Game" in Steam or accept an invite
(`net.invite_friends()` opens the overlay's invite dialog), and
`net.join_steam(lobby)` enters a lobby and connects to its owner.
`net.find_lobbies()` lists the lobbies Steam reports (in the editor's
simulated Steam, every open one; friends-only lobbies on real Steam are
found through the friends list instead). Steam relays the traffic, so nobody forwards ports and nobody's
IP address is shown. Everything else (spawning, Network Sync, messages) is
the same.

```spark
fn on_start() {
    let invite = net.pending_invite()   // the game was started from an invite
    if invite != "" {
        net.join_steam(invite)
    }
}
```

In the editor the simulated Steam keeps lobbies inside the editor (headless
clients can join them). The project needs an App ID (Project Settings →
Steam) and the export a Steam player; see
[shipping.md](shipping.md#online-games).

## Limits and protection

Players can run modified games, so the host trusts nothing a client sends:

* State is accepted only for entities the sender owns, with finite numbers
  within ±10 000 000 and sane scales; script variables only when the
  entity's Network Sync lists them and the value has the variable's type.
* Messages and remote calls are checked against the receiving function's
  type; anything else is ignored with one warning per kind.
* Each client may send at most 600 messages and 512 KiB per second (with
  bursts of twice that); more is dropped, and a client that keeps flooding
  is kicked. A single message is at most 64 KiB.
* Connections need a handshake with a cookie (no spoofed addresses), every
  packet carries the connection's token, and a peer silent for 10 seconds
  is dropped.

What the protocol does **not** do: encrypt traffic, or stop a player from
cheating with what their own game *is* authority for (their own
character's position). Keep important decisions (scores, damage, pickups)
on the host.

## Shipping

The exported game needs nothing extra for online play over the internet or a
LAN: the networking is part of the player. Players hosting a game must be
reachable on its UDP port; see [shipping.md](shipping.md#online-games) for
ports, routers, firewalls and Steam.
