--!strict

export type Validator = (value: any) -> (boolean, string?)

export type TupleValidator = (...any) -> (boolean, string?)

export type EndpointKind = "event" | "unreliable" | "request"

export type EventKind = "event" | "unreliable"

export type Endpoint = {
	module: string,
	name: string,
	kind: EndpointKind,
}

export type Check = (player: any, endpoint: Endpoint, ...any) -> (boolean, ...string?)

export type WireEncoding = "standard" | "buffer"

export type u8 = number
export type u16 = number
export type u32 = number
export type i8 = number
export type i16 = number
export type i32 = number
export type f32 = number

export type EndpointOptions = {
	checks: { Check }?,
	wire: WireEncoding?,
	batch: boolean?,
}

export type ServerModuleCheckMeta = {
	hasModuleChecks: boolean?,
	moduleCheckCount: number?,
	endpoints: { [string]: number | boolean }?,
}

export type EventMarker<T = (...any) -> ()> = {
	__rogrid_endpoint: boolean,
	kind: "event",
	handler: T,
	options: EndpointOptions?,
	checks: { Check }?,
	source: string?,
}

export type UnreliableMarker<T = (...any) -> ()> = {
	__rogrid_endpoint: boolean,
	kind: "unreliable",
	handler: T,
	options: EndpointOptions?,
	checks: { Check }?,
	source: string?,
}

export type RequestMarker<T = (...any) -> any> = {
	__rogrid_endpoint: boolean,
	kind: "request",
	handler: T,
	options: EndpointOptions?,
	checks: { Check }?,
	source: string?,
}

export type EndpointMarker = EventMarker<any> | UnreliableMarker<any> | RequestMarker<any>

export type EncodeArgsFn = (...any) -> (boolean, any, { any }?, number?)
export type DecodeArgsFn = (rawBuf: any, ...any) -> (boolean, any, ...any)
export type EncodeRequestFn = (requestId: number, ...any) -> (boolean, any, { any }?, number?)
export type EncodeReturnFn = (value: any) -> (boolean, any, { any }?, number?)
export type EncodeReplyOkFn = (requestId: number, value: any) -> (boolean, any, { any }?, number?)
export type DecodeReturnFn = (rawBuf: any, offset: number, ...any) -> (boolean, any, any?)

-- Callers must pass `effCap = math.min(buffer.len(buf), maxB)` as `cap` so generated
-- writers can guard both buffer capacity and `maxB` in a single `_end > cap` check.
export type BatchWriteArgsFn = (
	buf: buffer,
	off: number,
	cap: number,
	refs: { any }?,
	rc: number,
	maxB: number,
	...any
) -> (boolean, any, number, number)
-- Pure single-message decoder for batched requests.
export type BatchReadArgsFn = (
	buf: buffer,
	off: number,
	len: number,
	refs: { any }?,
	ri: number,
	rc: number,
	budget: number
) -> (boolean, any, number, number, number, ...any)
-- Fused RLE run-loop decoder + dispatcher for batched events.
-- Contract:
--   onErr ~= nil (fast path):
--     server: `_pcall(fn, ctx, ...args)` -> `onErr(err)`
--     client: `_pcall(fn, ...args)` -> `onErr(ctx, err)`
--   onErr == nil (slow / inspector / pre-registration path):
--     server: `fn(ctx, exactBytes, ...args)`
--     client: `fn(ctx, ...args)`
export type BatchReadEventsFn = (
	buf: buffer,
	off: number,
	len: number,
	refs: { any }?,
	ri: number,
	rc: number,
	budget: number,
	count: number,
	fn: any,
	ctx: any,
	onErr: any
) -> (boolean, any, number, number, number)
export type BatchWriteReturnFn = (
	buf: buffer,
	off: number,
	cap: number,
	refs: { any }?,
	rc: number,
	maxB: number,
	val: any
) -> (boolean, any, number, number)
export type BatchReadReturnFn = (
	buf: buffer,
	off: number,
	len: number,
	refs: { any }?,
	ri: number,
	rc: number,
	budget: number
) -> (boolean, any, number, number, number, any)

export type ServerEndpointSchema = {
	kind: EndpointKind,
	wire: WireEncoding?,
	batch: boolean?,
	batchId: number?,
	replyBatchId: number?,
	paramCount: number?,
	maxBytes: number?,
	staticSize: number?,
	hasRefs: boolean?,
	returnHasRefs: boolean?,
	validateArgs: TupleValidator?,
	validateReturn: Validator?,
	encodeArgs: EncodeArgsFn?,
	encodeRequest: EncodeRequestFn?,
	decodeArgs: DecodeArgsFn?,
	encodeReturn: EncodeReturnFn?,
	encodeReplyOk: EncodeReplyOkFn?,
	decodeReturn: DecodeReturnFn?,
	writeArgs: BatchWriteArgsFn?,
	readArgs: BatchReadArgsFn?,
	readEvents: BatchReadEventsFn?,
	writeReturn: BatchWriteReturnFn?,
	readReturn: BatchReadReturnFn?,
}

export type ClientEndpointSchema = {
	kind: EventKind,
	wire: WireEncoding?,
	batch: boolean?,
	batchId: number?,
	paramCount: number?,
	staticSize: number?,
	hasRefs: boolean?,
	validateArgs: TupleValidator?,
	encodeArgs: EncodeArgsFn?,
	decodeArgs: DecodeArgsFn?,
	writeArgs: BatchWriteArgsFn?,
	readEvents: BatchReadEventsFn?,
}

export type StateWriteValueFn = (
	buf: buffer,
	off: number,
	refs: { any }?,
	rc: number,
	val: any,
	maxB: number
) -> (buffer, number, number)
export type StateReadValueFn = (
	buf: buffer,
	off: number,
	len: number,
	refs: { any }?,
	ri: number,
	rc: number,
	budget: number
) -> (any, number, number, number)
export type StateWriteDeltaFn = (
	buf: buffer,
	off: number,
	refs: { any }?,
	rc: number,
	prev: any,
	cur: any,
	maxB: number
) -> (boolean, buffer, number, number)
export type StateApplyDeltaFn = (
	buf: buffer,
	off: number,
	len: number,
	refs: { any }?,
	ri: number,
	rc: number,
	budget: number,
	cur: any
) -> (any, number, number, number)

export type MapKeyKind = "Player" | "string" | "number"

export type StateSchema = {
	kind: "state" | "playerState" | "savedState" | "mirrorState" | "publicMap" | "privateMap",
	keyKind: MapKeyKind?,
	managed: boolean?,
	reconcileShape: any?,
	id: number?,
	key: string?,
	hasRefs: boolean?,
	validateValue: Validator,
	writeValue: StateWriteValueFn?,
	readValue: StateReadValueFn?,
	writeDelta: StateWriteDeltaFn?,
	applyDelta: StateApplyDeltaFn?,
}

export type StateHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "state",
	get: () -> T,
	set: (nextState: T) -> (),
	update: (mutator: (draft: T) -> ()) -> (),
}

export type PlayerStateHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "playerState",
	get: (player: any) -> T,
	set: (player: any, nextState: T) -> (),
	update: (player: any, mutator: (draft: T) -> ()) -> (),
}

export type SavedStateStatus = "pending" | "attached" | "detached"

export type SavedStateAttachReason =
	"player_left"
	| "already_attached"
	| "detached"
	| "session_dead"
	| "invalid_data"
	| "commit_failed"

export type SavedStateSession = {
	alive: () -> boolean,
	release: () -> (),
}

export type SavedStateBinding<T = any> = {
	commit: (nextState: T) -> (),
	read: (() -> any)?,
	alive: (() -> boolean)?,
	release: (() -> ())?,
	session: SavedStateSession?,
}

export type SavedStateHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "savedState",
	get: (player: any) -> T,
	attach: (player: any, loadedData: any, binding: SavedStateBinding<T>) -> (boolean, SavedStateAttachReason?, string?),
	set: (player: any, nextState: T) -> (),
	update: (player: any, mutator: (draft: T) -> ()) -> (),
	finalize: (player: any) -> (),
	detach: (player: any) -> (),
	beforeDetach: (player: any, fn: () -> ()) -> () -> (),
	status: (player: any) -> SavedStateStatus,
	canWrite: (player: any) -> boolean,
	defaults: () -> T,
}

export type MirrorStateHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "mirrorState",
	get: (player: any) -> T,
	sync: (player: any, data: T) -> (boolean, string?),
	detach: (player: any) -> (),
	status: (player: any) -> SavedStateStatus,
	validate: Validator,
	defaults: () -> T,
}

export type PublicPlayerMapHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "publicMap",
	keyKind: "Player",
	get: (player: any) -> T,
	all: () -> { [any]: T },
	set: (player: any, nextRow: T) -> (),
	update: (player: any, mutator: (draft: T) -> ()) -> (),
}

export type PublicKeyedMapHandle<K = any, T = any> = {
	__rogrid_state: boolean,
	kind: "publicMap",
	keyKind: "string" | "number",
	get: (key: K) -> T?,
	all: () -> { [K]: T },
	add: (key: K) -> (),
	set: (key: K, nextRow: T) -> (),
	update: (key: K, mutator: (draft: T) -> ()) -> (),
	remove: (key: K) -> (),
}

export type PrivatePlayerMapHandle<T = any> = {
	__rogrid_state: boolean,
	kind: "privateMap",
	keyKind: "Player",
	get: (player: any) -> T,
	all: () -> { [any]: T },
	set: (player: any, nextRow: T) -> (),
	update: (player: any, mutator: (draft: T) -> ()) -> (),
	setViewers: (player: any, players: { any }) -> (),
}

export type PrivateKeyedMapHandle<K = any, T = any> = {
	__rogrid_state: boolean,
	kind: "privateMap",
	keyKind: "string" | "number",
	get: (key: K) -> T?,
	all: () -> { [K]: T },
	add: (key: K) -> (),
	set: (key: K, nextRow: T) -> (),
	update: (key: K, mutator: (draft: T) -> ()) -> (),
	remove: (key: K) -> (),
	setViewers: (key: K, players: { any }) -> (),
}

export type StateConnection = {
	Disconnect: (self: any) -> (),
}

export type Destroyable = {
	Destroy: (self: any) -> (),
}

export type Cleanable = (() -> ...any) | RBXScriptConnection | StateConnection | Instance | Destroyable | thread

export type ClientStateProxy<T = any> = {
	isReady: () -> boolean,
	peek: () -> T?,
	get: () -> T,
	watch: (fn: (value: T, previous: T?) -> ()) -> StateConnection,
	subscribe: (fn: (value: T?, ready: boolean) -> ()) -> StateConnection,
}

export type ClientManagedStateProxy<T = any> = {
	isReady: () -> boolean,
	peek: () -> T?,
	get: () -> T,
	watch: (fn: (value: T, previous: T?) -> ()) -> StateConnection,
	subscribe: (fn: (value: T?, ready: boolean) -> ()) -> StateConnection,
}

export type ClientMapProxy<K = any, T = any> = {
	isReady: () -> boolean,
	peek: (key: K) -> T?,
	peekAll: () -> { [K]: T }?,
	get: (key: K) -> T?,
	all: () -> { [K]: T },
	watch: (key: K, fn: (value: T?, previous: T?) -> ()) -> StateConnection,
	watchAll: (fn: (key: K, value: T?, previous: T?) -> ()) -> StateConnection,
	subscribe: (fn: (all: { [K]: T }?, ready: boolean) -> ()) -> StateConnection,
	subscribeKey: (key: K, fn: (value: T?, ready: boolean) -> ()) -> StateConnection,
}

export type RuntimeSchema = {
	revision: string,
	reliableBatch: boolean?,
	maxPacketBytes: number?,
	maxBatchMessages: number?,
	stateWire: WireEncoding?,
	globalStateCount: number?,
	server: { [string]: { [string]: ServerEndpointSchema } },
	client: { [string]: { [string]: ClientEndpointSchema } },
	state: { [string]: { [string]: StateSchema } }?,
	playerState: { [string]: { [string]: StateSchema } }?,
	savedState: { [string]: { [string]: StateSchema } }?,
	mirrorState: { [string]: { [string]: StateSchema } }?,
	publicMap: { [string]: { [string]: StateSchema } }?,
	privateMap: { [string]: { [string]: StateSchema } }?,
	serverTags: { [string]: string }?,
	clientTags: { [string]: string }?,
}

export type ServerEventProxy = {
	fire: (...any) -> (),
}

export type ServerRequestProxy = {
	invoke: (...any) -> any,
	invokeWithTimeout: (timeout: number, ...any) -> any,
}

export type ClientEventProxy = {
	fire: (player: any, ...any) -> (),
	fireAll: (...any) -> (),
	fireExcept: (excludedPlayer: any, ...any) -> (),
	fireList: (players: { any }, ...any) -> (),
}

export type TaskLike = {
	spawn: (fnOrThread: any, ...any) -> thread,
	defer: ((fnOrThread: any, ...any) -> thread)?,
	delay: (duration: number, fnOrThread: any, ...any) -> thread,
	cancel: (thread: thread) -> (),
	wait: ((duration: number?) -> number)?,
}

export type RuntimeEnv = {
	ReplicatedStorage: any?,
	ServerStorage: any?,
	Players: any?,
	CollectionService: any?,
	Heartbeat: any?,
	clock: (() -> number)?,
	InstanceNew: ((className: string) -> any)?,
	task: TaskLike?,
	warn: ((...any) -> ())?,
	typeof: ((value: any) -> string)?,
	isServer: boolean?,
	isClient: boolean?,
	isStudio: boolean?,
	constructors: { [string]: any }?,
	Enum: any?,
	stateChunkBytes: number?,
	bindToClose: ((callback: () -> ()) -> ())?,
}

return {}
