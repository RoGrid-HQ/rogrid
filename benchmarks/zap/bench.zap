-- Equivalent Zap IDL schema for RoGrid's 6 benchmark scenarios.
-- Compile with `zap benchmarks/zap/bench.zap` (tested against Zap 0.6+).

opt server_output = "out/server.luau"
opt client_output = "out/client.luau"

type EntityState = enum { Idle, Run, Jump }
type Rarity = enum { Common, Rare, Epic }

type EntitySnapshot = struct {
    id: u16,
    pos: Vector3,
    hp: f32,
    state: EntityState,
}

type Loadout = struct {
    id: u16,
    name: string.utf8,
    rarity: Rarity,
    icon: string.utf8?,
    tags: string.utf8[],
    stats: map { [string.utf8]: f64 },
}

event SetReady = {
    from: Client,
    type: Reliable,
    call: SingleSync,
    data: boolean,
}

event Aim = {
    from: Client,
    type: Unreliable,
    call: SingleSync,
    data: Vector3,
}

event MoveTick = {
    from: Client,
    type: Unreliable,
    call: SingleSync,
    data: (seq: u32, pos: Vector3, dir: Vector3, jumping: boolean, sprinting: boolean),
}

event SyncCFrames = {
    from: Client,
    type: Unreliable,
    call: SingleSync,
    data: CFrame[],
}

event Snapshot = {
    from: Client,
    type: Unreliable,
    call: SingleSync,
    data: EntitySnapshot[],
}

funct GetLoadout = {
    call: Sync,
    args: u16,
    rets: Loadout,
}

event HitBurst = {
    from: Client,
    type: Reliable,
    call: SingleSync,
    data: (targetId: u16, dmg: u16, crit: boolean),
}

event DamageBroadcast = {
    from: Server,
    type: Reliable,
    call: SingleSync,
    data: (targetId: u16, dmg: u16, crit: boolean),
}
