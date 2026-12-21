/**
 * Shared constants, protocol defaults, colors, and option lists for the OpenMix Companion module.
 */

export const DEFAULT_HOST = '127.0.0.1'
export const DEFAULT_HTTP_PORT = 8088
export const DEFAULT_TCP_PORT = 8099
export const DEFAULT_POLL_INTERVAL_MS = 1000
export const DEFAULT_IDLE_POLL_INTERVAL_MS = 5000
export const DEFAULT_REQUEST_TIMEOUT_MS = 5000
export const DEFAULT_RECONNECT_MIN_MS = 1000
export const DEFAULT_RECONNECT_MAX_MS = 30000
export const MAX_TCP_LINE_BYTES = 65536

export const API_VERSION_HEADER = 'x-openmix-api-version'
export const EXPECTED_API_MAJOR = 1

export const STATUS = Object.freeze({
	Ok: 'ok',
	Connecting: 'connecting',
	Disconnected: 'disconnected',
	ConnectionFailure: 'connection_failure',
	BadConfig: 'bad_config',
	AuthenticationFailure: 'authentication_failure',
	UnknownWarning: 'unknown_warning',
})

export function rgb(r, g, b) {
	return ((r & 0xff) << 16) | ((g & 0xff) << 8) | (b & 0xff)
}

export const COLORS = Object.freeze({
	WHITE: rgb(255, 255, 255),
	BLACK: rgb(0, 0, 0),
	DARK_GRAY: rgb(32, 36, 44),
	MID_GRAY: rgb(64, 70, 82),
	RED: rgb(210, 32, 32),
	DARK_RED: rgb(120, 18, 18),
	GREEN: rgb(24, 160, 64),
	DARK_GREEN: rgb(16, 92, 40),
	AMBER: rgb(224, 152, 0),
	DARK_AMBER: rgb(138, 92, 0),
	BLUE: rgb(28, 108, 224),
	DARK_BLUE: rgb(20, 62, 128),
	PURPLE: rgb(128, 56, 200),
	CYAN: rgb(0, 150, 178),
})

export const MIX_CHOICES = Object.freeze([
	{ id: '0', label: 'Main (Mix 1)' },
	{ id: '1', label: 'Mix 2' },
	{ id: '2', label: 'Mix 3' },
	{ id: '3', label: 'Mix 4' },
])

export const OVERLAY_CHANNEL_CHOICES = Object.freeze([
	{ id: '1', label: 'Overlay 1' },
	{ id: '2', label: 'Overlay 2' },
	{ id: '3', label: 'Overlay 3' },
	{ id: '4', label: 'Overlay 4' },
	{ id: '5', label: 'Overlay 5' },
	{ id: '6', label: 'Overlay 6' },
	{ id: '7', label: 'Overlay 7' },
	{ id: '8', label: 'Overlay 8' },
])

export const STINGER_EFFECTS = Object.freeze(
	Array.from({ length: 8 }, (_, index) => 'Stinger' + (index + 1)),
)

export const TRANSITION_EFFECTS = Object.freeze([
	'Fade',
	'Zoom',
	'Wipe',
	'Slide',
	'Fly',
	'CrossZoom',
	'FlyRotate',
	'Cube',
	'CubeZoom',
	'VerticalWipe',
	'VerticalSlide',
	'Merge',
	'WipeReverse',
	'SlideReverse',
	...STINGER_EFFECTS,
])

export const AUDIO_BUS_TOKENS = Object.freeze(['M', 'A', 'B', 'C', 'D', 'E', 'F', 'G'])
export const AUX_BUS_TOKENS = Object.freeze(['A', 'B', 'C', 'D', 'E', 'F', 'G'])

export const AUDIO_BUS_CHOICES = Object.freeze([
	{ id: 'Master', label: 'Master (M)' },
	{ id: 'A', label: 'Bus A' },
	{ id: 'B', label: 'Bus B' },
	{ id: 'C', label: 'Bus C' },
	{ id: 'D', label: 'Bus D' },
	{ id: 'E', label: 'Bus E' },
	{ id: 'F', label: 'Bus F' },
	{ id: 'G', label: 'Bus G' },
])

export const AUX_BUS_CHOICES = Object.freeze([
	{ id: 'A', label: 'Bus A' },
	{ id: 'B', label: 'Bus B' },
	{ id: 'C', label: 'Bus C' },
	{ id: 'D', label: 'Bus D' },
	{ id: 'E', label: 'Bus E' },
	{ id: 'F', label: 'Bus F' },
	{ id: 'G', label: 'Bus G' },
])

export const MEDIA_CUE_CAPABILITY_NAMES = Object.freeze([
	'media_cues',
	'trim_cues',
	'trim_and_cues',
	'media_trim',
	'cues',
])

export const MEDIA_CUE_FUNCTION_NAMES = Object.freeze(['JumpToCue', 'NextCue', 'PreviousCue'])
