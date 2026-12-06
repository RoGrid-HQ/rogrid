--!strict

export type Validator = (value: any) -> (boolean, string?)

export type TupleValidator = (...any) -> (boolean, string?)

export type EndpointKind = "event" | "unreliable" | "request"

export type EventKind = "event" | "unreliable"

export type Endpoint = {
	read module: string,
	read name: string,
	read kind: EndpointKind,
}

export type Check = (player: any, endpoint: Endpoint, ...any) -> (boolean, ...string?)

export type EndpointOptions = {
	read checks: { read Check }?,
}

export type ServerModuleCheckMeta = {
	read hasModuleChecks: boolean?,
	read moduleCheckCount: number?,
	read endpoints: { [string]: number | boolean }?,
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

export type ServerEndpointSchema = {
	kind: EndpointKind,
	validateArgs: TupleValidator?,
	validateReturn: Validator?,
}

export type ClientEndpointSchema = {
	kind: EventKind,
	validateArgs: TupleValidator?,
}

export type StateSchema = {
	kind: "state" | "playerState",
	validateValue: Validator,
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

export type StateConnection = {
	Disconnect: (self: any) -> (),
}

export type ClientStateProxy<T = any> = {
	get: () -> T,
	watch: (fn: (value: T, previous: T?) -> ()) -> StateConnection,
}

export type RuntimeSchema = {
	revision: string,
	server: { [string]: { [string]: ServerEndpointSchema } },
	client: { [string]: { [string]: ClientEndpointSchema } },
	state: { [string]: { [string]: StateSchema } }?,
	playerState: { [string]: { [string]: StateSchema } }?,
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
}

return {}
