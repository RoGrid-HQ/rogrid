--!strict
--!optimize 2

local Types = require("@self/Types")
local Validators = require("@self/Validators")
local Env = require("@self/Env")
local Lifecycle = require("@self/Lifecycle")
local State = require("@self/State")
local StateWire = require("@self/StateWire")
local ServerState = require("@self/ServerState")
local SavedState = require("@self/SavedState")
local Maps = require("@self/Maps")
local Batch = require("@self/Batch")
local Server = require("@self/Server")
local Client = require("@self/Client")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

export type WireEncoding = Types.WireEncoding
export type u8 = Types.u8
export type u16 = Types.u16
export type u32 = Types.u32
export type i8 = Types.i8
export type i16 = Types.i16
export type i32 = Types.i32
export type f32 = Types.f32

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator
export type EndpointKind = Types.EndpointKind
export type EventKind = Types.EventKind
export type Endpoint = Types.Endpoint
export type Check = Types.Check
export type EndpointOptions = Types.EndpointOptions
export type ServerModuleCheckMeta = Types.ServerModuleCheckMeta
export type EventMarker<T = (...any) -> ()> = Types.EventMarker<T>
export type UnreliableMarker<T = (...any) -> ()> = Types.UnreliableMarker<T>
export type RequestMarker<T = (...any) -> any> = Types.RequestMarker<T>
export type EndpointMarker = Types.EndpointMarker
export type StateSchema = Types.StateSchema
export type MapKeyKind = Types.MapKeyKind
export type StateHandle<T = any> = Types.StateHandle<T>
export type PlayerStateHandle<T = any> = Types.PlayerStateHandle<T>
export type SavedStateStatus = Types.SavedStateStatus
export type SavedStateAttachReason = Types.SavedStateAttachReason
export type SavedStateSession = Types.SavedStateSession
export type SavedStateBinding<T = any> = Types.SavedStateBinding<T>
export type SavedStateHandle<T = any> = Types.SavedStateHandle<T>
export type MirrorStateHandle<T = any> = Types.MirrorStateHandle<T>
export type PublicPlayerMapHandle<T = any> = Types.PublicPlayerMapHandle<T>
export type PublicKeyedMapHandle<K = any, T = any> = Types.PublicKeyedMapHandle<K, T>
export type PrivatePlayerMapHandle<T = any> = Types.PrivatePlayerMapHandle<T>
export type PrivateKeyedMapHandle<K = any, T = any> = Types.PrivateKeyedMapHandle<K, T>
export type StateConnection = Types.StateConnection
export type ClientStateProxy<T = any> = Types.ClientStateProxy<T>
export type ClientManagedStateProxy<T = any> = Types.ClientManagedStateProxy<T>
export type ClientMapProxy<K = any, T = any> = Types.ClientMapProxy<K, T>
export type ServerEndpointSchema = Types.ServerEndpointSchema
export type ClientEndpointSchema = Types.ClientEndpointSchema
export type RuntimeSchema = Types.RuntimeSchema
export type ServerEventProxy = Types.ServerEventProxy
export type ServerRequestProxy = Types.ServerRequestProxy
export type ClientEventProxy = Types.ClientEventProxy
export type RuntimeEnv = Types.RuntimeEnv

local PUBLIC_VALIDATORS = table.freeze({
	boolean = Validators.boolean,
	number = Validators.number,
	u8 = Validators.u8,
	u16 = Validators.u16,
	u32 = Validators.u32,
	i8 = Validators.i8,
	i16 = Validators.i16,
	i32 = Validators.i32,
	f32 = Validators.f32,
	string = Validators.string,
	utf8String = Validators.utf8String,
	buffer = Validators.buffer,
	nilType = Validators.nilType,
	literal = Validators.literal,
	datatype = Validators.datatype,
	instance = Validators.instance,
	enum = Validators.enum,
	enumItem = Validators.enumItem,
	optional = Validators.optional,
	array = Validators.array,
	plainArray = Validators.plainArray,
	map = Validators.map,
	plainMap = Validators.plainMap,
	record = Validators.record,
	plainRecord = Validators.plainRecord,
	union = Validators.union,
	tuple = Validators.tuple,
})

local internal = table.freeze({
	setEnv = Env.setEnv,
	resetEnv = Env.resetEnv,
	getPlayers = Env.getPlayers,
	getTask = Env.getTask,
	getServerStorage = Env.getServerStorage,
	getReplicatedStorage = Env.getReplicatedStorage,
	isStudioEnv = Env.isStudioEnv,
	deepClone = State.deepClone,
	runSyncNoYield = State.runSyncNoYield,
	createSavedState = SavedState.createSavedState,
	createMirrorState = SavedState.createMirrorState,
	bindToClose = Env.bindToClose,
	isClosing = Env.isClosing,
	logWarn = Env.logWarn,
	resolveServerLib = Env.resolveServerLib,
	resolveMockOption = Env.resolveMockOption,
	isPlayerConnected = Env.isPlayerConnected,
	assertOptionalFn = Env.assertOptionalFn,
	attachInspector = Server.attachInspector,
	initServer = Server.initServer,
	flushStates = StateWire.flushStates,
	flush = Batch.flush,
	registerServerModule = Server.registerServerModule,
	markServerReady = Server.markServerReady,
	initClient = Client.initClient,
	registerClientModule = Client.registerClientModule,
	createServerEventProxy = Client.createServerEventProxy,
	createServerRequestProxy = Client.createServerRequestProxy,
	createClientEventProxy = Server.createClientEventProxy,
	createGlobalStateProxy = Client.createGlobalStateProxy,
	createPlayerStateProxy = Client.createPlayerStateProxy,
	createManagedStateProxy = Client.createManagedStateProxy,
	createPublicMapProxy = Client.createPublicMapProxy,
	createPrivateMapProxy = Client.createPrivateMapProxy,
})

local RoGrid = {
	Validators = PUBLIC_VALIDATORS,
	checks = Server.checks,
	event = Server.event,
	unreliable = Server.unreliable,
	request = Server.request,
	tag = Lifecycle.tag,
	onPlayer = Lifecycle.onPlayer,
	onLeave = Lifecycle.onLeave,
	flush = Batch.flush,
	state = ServerState.state,
	playerState = ServerState.playerState,
	savedState = SavedState.savedState,
	mirrorState = SavedState.mirrorState,
	detach = SavedState.detach,
	publicMap = Maps.publicMap,
	privateMap = Maps.privateMap,
	_internal = internal,
}

Env.setRoGridFacade(RoGrid)

return table.freeze(RoGrid)
