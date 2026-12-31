/**
 * Authoritative client-side studio state model.
 * Bootstrapped from HTTP `GET /api/v1/state` + `GET /api/v1/diagnostics` and
 * updated incrementally from TCP `SUBSCRIBE TALLY` and `SUBSCRIBE ACTS`.
 */

import { redactSecrets } from './config.js'
import {
	AUDIO_BUS_TOKENS,
	MEDIA_CUE_CAPABILITY_NAMES,
	MEDIA_CUE_FUNCTION_NAMES,
	OVERLAY_CHANNEL_CHOICES,
} from './constants.js'

const BUS_BIT_ORDER = ['M', 'A', 'B', 'C', 'D', 'E', 'F', 'G']

/**
 * Parses `AudioBusRouting` from Rust `bitflags` serde JSON (`"MASTER | BUS_A"`,
 * comma-separated `"M,A"`, integer bitmask, or `{ bits }`).
 */
export function parseAudioBusRouting(raw) {
	const result = { M: false, A: false, B: false, C: false, D: false, E: false, F: false, G: false }
	if (raw === null || raw === undefined) return result

	if (typeof raw === 'number' && Number.isFinite(raw)) {
		for (let i = 0; i < BUS_BIT_ORDER.length; i++) {
			result[BUS_BIT_ORDER[i]] = Boolean(raw & (1 << i))
		}
		return result
	}

	if (typeof raw === 'object') {
		if (typeof raw.bits === 'number') {
			return parseAudioBusRouting(raw.bits)
		}
		for (const token of BUS_BIT_ORDER) {
			if (token in raw) result[token] = Boolean(raw[token])
		}
		return result
	}

	if (typeof raw === 'string') {
		const parts = raw
			.split(/[|,\s]+/)
			.map((part) => part.trim().toUpperCase())
			.filter(Boolean)
		for (const part of parts) {
			if (part === 'MASTER' || part === 'M') {
				result.M = true
			} else if (part.startsWith('BUS_') && part.length === 5) {
				const letter = part.slice(4)
				if (letter in result) result[letter] = true
			} else if (part.length === 1 && part in result) {
				result[part] = true
			}
		}
	}
	return result
}

/**
 * Normalizes a Rust `StreamStatus` JSON value.
 */
export function parseStreamStatus(raw) {
	if (typeof raw === 'string') {
		const lower = raw.toLowerCase()
		if (lower === 'live') {
			return { kind: 'Live', label: 'LIVE', isActive: true, isLive: true, isError: false }
		}
		if (lower === 'connecting') {
			return { kind: 'Connecting', label: 'CONNECTING', isActive: true, isLive: false, isError: false }
		}
		if (lower === 'stopped') {
			return { kind: 'Stopped', label: 'OFF', isActive: false, isLive: false, isError: false }
		}
		if (lower === 'reconnecting') {
			return { kind: 'Reconnecting', label: 'RECONNECTING', isActive: true, isLive: false, isError: false }
		}
		if (lower === 'error') {
			return { kind: 'Error', label: 'ERROR', isActive: false, isLive: false, isError: true }
		}
	}
	if (raw && typeof raw === 'object') {
		if ('Reconnecting' in raw) {
			const attempt = raw.Reconnecting?.attempt ?? 1
			return {
				kind: 'Reconnecting',
				label: `RECONNECTING (${attempt})`,
				isActive: true,
				isLive: false,
				isError: false,
			}
		}
		if ('Error' in raw) {
			return {
				kind: 'Error',
				label: 'ERROR',
				isActive: false,
				isLive: false,
				isError: true,
				errorMessage: String(raw.Error ?? ''),
			}
		}
	}
	return { kind: 'Stopped', label: 'OFF', isActive: false, isLive: false, isError: false }
}

/**
 * Formats non-negative milliseconds as `MM:SS` or `HH:MM:SS` (when `alwaysHours` or >= 1h).
 */
export function formatDurationMs(ms, { alwaysHours = false } = {}) {
	if (ms === null || ms === undefined || !Number.isFinite(ms)) return '--:--'
	const totalSeconds = Math.max(0, Math.floor(ms / 1000))
	const hours = Math.floor(totalSeconds / 3600)
	const minutes = Math.floor((totalSeconds % 3600) / 60)
	const seconds = totalSeconds % 60
	const mm = String(minutes).padStart(2, '0')
	const ss = String(seconds).padStart(2, '0')
	if (alwaysHours || hours > 0) {
		const hh = String(hours).padStart(2, '0')
		return `${hh}:${mm}:${ss}`
	}
	return `${mm}:${ss}`
}

/**
 * Formats signed milliseconds with explicit `+` / `-` sign (`+MM:SS`, `-MM:SS`, or `00:00`).
 */
export function formatSignedMs(ms) {
	if (ms === null || ms === undefined || !Number.isFinite(ms)) return '--:--'
	if (ms === 0) return '00:00'
	const sign = ms > 0 ? '+' : '-'
	return `${sign}${formatDurationMs(Math.abs(ms))}`
}

function activePlaylistEntry(input) {
	if (input.source?.kind !== 'playlist' || !Array.isArray(input.source.items)) return null
	const active = input.playback.active_playlist_index
	const index = Number.isInteger(active) ? active : 0
	return input.source.items[index] ?? null
}

/**
 * Computes playable remaining time and active cue label for an input record,
 * honoring per-entry playlist trim/skip/cue precedence (Spec 16 §2.1–2.2).
 */
export function computeMediaTiming(input) {
	if (!input || !input.playback) {
		return { remainingMs: null, activeCueLabel: '' }
	}
	const playback = input.playback
	const entry = activePlaylistEntry(input)

	const durationMs = Number(playback.duration_ms || entry?.duration_ms || 0)
	const markInMs = entry?.mark_in_ms ?? playback.mark_in_ms ?? null
	const markOutMs = entry?.mark_out_ms ?? playback.mark_out_ms ?? null
	const skips = Array.isArray(entry?.skip_segments)
		? entry.skip_segments
		: Array.isArray(playback.skip_segments)
			? playback.skip_segments
			: []
	const cues = Array.isArray(entry?.cues)
		? entry.cues
		: Array.isArray(playback.cues)
			? playback.cues
			: []

	const positionMs = Number(playback.position_ms ?? 0)
	let outMs = durationMs
	if (markOutMs !== null && markOutMs !== undefined) {
		outMs = durationMs > 0 ? Math.min(Number(markOutMs), durationMs) : Number(markOutMs)
	}
	const inMs = markInMs !== null && markInMs !== undefined ? Number(markInMs) : 0

	let remainingMs = null
	if (outMs > 0) {
		const effectivePos = Math.max(positionMs, inMs)
		if (effectivePos >= outMs) {
			remainingMs = 0
		} else {
			let skippedAhead = 0
			for (const skip of skips) {
				const start = Math.max(Number(skip.start_ms ?? 0), effectivePos)
				const end = Math.min(Number(skip.end_ms ?? 0), outMs)
				if (end > start) skippedAhead += end - start
			}
			remainingMs = Math.max(0, outMs - effectivePos - skippedAhead)
		}
	}

	let activeCueLabel = ''
	if (cues.length > 0) {
		for (const cue of cues) {
			if (Number(cue.position_ms ?? 0) <= positionMs) {
				activeCueLabel = String(cue.label ?? '')
			}
		}
	}

	return { remainingMs, activeCueLabel }
}

function defaultAudioBus(id, name) {
	return { id, name, volume: 100, muted: false, solo: false }
}

function normalizeRundownStatus(raw) {
	const value = String(raw ?? 'Idle').toLowerCase()
	if (value === 'running' || value === 'run') return 'Running'
	if (value === 'held' || value === 'hold') return 'Held'
	return 'Idle'
}

const SEVERITY_RANK = Object.freeze({
	pass: 0,
	unknown: 1,
	warning: 2,
	error: 3,
})

export function computePreflightSeverity(preflight) {
	if (!preflight) return 'unchecked'
	const freshness = String(preflight.freshness ?? 'unchecked').toLowerCase()
	if (freshness !== 'fresh') return freshness
	const checks = Array.isArray(preflight.checks) ? preflight.checks : []
	if (checks.length === 0) return 'pass'
	let worst = 'pass'
	for (const check of checks) {
		const sev = String(check?.severity ?? 'unknown').toLowerCase()
		if ((SEVERITY_RANK[sev] ?? 1) > (SEVERITY_RANK[worst] ?? 0)) {
			worst = sev
		}
	}
	return worst
}

export class StudioState {
	constructor() {
		this.reset()
	}

	reset(auth) {
		this.auth = auth
		this.versionInfo = null
		this.capabilities = new Set()
		this.functionNames = new Set()

		this.revision = null
		this.clockUs = 0
		this.inputs = []
		this.inputsById = new Map()
		this.inputsBySlot = new Map()
		this.dataSources = []

		this.mixes = [0, 1, 2, 3].map((index) => ({
			index,
			program: null,
			preview: null,
			fadeToBlack: false,
		}))

		// Authoritative Main tally digits ('0' | '1' | '2') indexed by 1-based slot
		this.tallyBySlot = new Map()
		this.hasTcpTally = false

		this.overlays = OVERLAY_CHANNEL_CHOICES.map(({ id }) => ({
			channel: Number(id),
			state: 'Off',
			active: false,
			previewing: false,
			input: null,
		}))

		this.dynamicInputs = [null, null, null, null]

		this.audio = {
			Master: defaultAudioBus('Master', 'Master'),
			A: defaultAudioBus('BusA', 'Bus A'),
			B: defaultAudioBus('BusB', 'Bus B'),
			C: defaultAudioBus('BusC', 'Bus C'),
			D: defaultAudioBus('BusD', 'Bus D'),
			E: defaultAudioBus('BusE', 'Bus E'),
			F: defaultAudioBus('BusF', 'Bus F'),
			G: defaultAudioBus('BusG', 'Bus G'),
			headphonesMuted: false,
		}

		this.outputs = {
			recording: { active: false, paused: false, elapsedMs: 0 },
			streaming: {
				anyActive: false,
				channels: [1, 2, 3].map((channel) => ({
					channel,
					status: parseStreamStatus('Stopped'),
					elapsedMs: 0,
				})),
			},
			external: { active: false, elapsedMs: 0 },
			virtualCamera: { active: false },
			dualCanvas: { enabled: false, safeArea: 'None', program: '' },
			isoRecorder: { active: false, elapsedMs: 0 },
			fullscreen: { output1: false, output2: false, combined: false },
		}

		this.replay = {
			recording: false,
			selectedChannel: 'a',
			selectedBank: 0,
			channels: [
				{ channel: 'a', playing: false, speed: 1, activeCamera: 0 },
				{ channel: 'b', playing: false, speed: 1, activeCamera: 0 },
			],
			eventsCount: 0,
		}

		this.preflight = {
			revision: null,
			freshness: 'unchecked',
			checks: [],
			worstSeverity: 'unchecked',
		}

		this.duckingEnabled = false
		this.loudnessTarget = -14
		this.autoSwitch = { present: false, enabled: false, status: 'Disabled', switches: 0 }
		this.macros = { list: [], runningIds: new Set() }

		this.rundown = {
			present: false,
			name: '',
			status: 'Idle',
			autoAdvanceEnabled: false,
			activeCueId: null,
			nextCueId: null,
			cueElapsedMs: 0,
			cueRemainingMs: null,
			showPlannedMs: 0,
			showElapsedMs: 0,
			showVarianceMs: 0,
			overtime: false,
			fault: false,
			cues: [],
		}

		// Live captions is capability-gated so older v1 servers retain their
		// existing Companion surface unchanged.
		this.captions = {
			enabled: false,
			liveText: '',
		}
	}

	/**
	 * Records server version metadata and capabilities from `GET /api/v1/version`
	 * plus optional function catalog names from `GET /api/v1/functions`.
	 */
	setVersionInfo(versionInfo, functions = []) {
		this.versionInfo = versionInfo
		this.capabilities = new Set(
			Array.isArray(versionInfo?.capabilities) ? versionInfo.capabilities : [],
		)
		this.functionNames = new Set(
			Array.isArray(functions)
				? functions.map((fn) => String(fn?.name ?? '')).filter(Boolean)
				: [],
		)
	}

	hasCapability(name) {
		return this.capabilities.has(name)
	}

	supportsRundown() {
		return this.capabilities.has('rundown')
	}

	supportsAutoSwitch() {
		return this.capabilities.has('voice_auto_switch')
	}

	supportsMacros() {
		return this.capabilities.has('macros')
	}

	applyMacrosSnapshot(raw) {
		const list = Array.isArray(raw?.macros) ? raw.macros : []
		const validIds = new Set()
		this.macros.list = list
			.filter((m) => m && typeof m.id === 'string')
			.map((m) => {
				validIds.add(m.id)
				return {
					id: m.id,
					name: typeof m.name === 'string' && m.name.trim() ? m.name : m.id,
					category: typeof m.category === 'string' ? m.category : 'None',
				}
			})
		for (const id of [...this.macros.runningIds]) {
			if (!validIds.has(id)) {
				this.macros.runningIds.delete(id)
			}
		}
	}

	/**
	 * Applies live macro runtime status from `GET /api/v1/macros` (`response.runtime`).
	 * Returns `true` when the set of running macro IDs changed.
	 */
	applyMacrosRuntime(runtime) {
		const validIds = new Set(this.macros.list.map((m) => m.id))
		const nextIds = Array.isArray(runtime?.running_macro_ids)
			? runtime.running_macro_ids.filter((id) => typeof id === 'string' && validIds.has(id))
			: []
		const nextSet = new Set(nextIds)
		const changed =
			nextSet.size !== this.macros.runningIds.size ||
			[...nextSet].some((id) => !this.macros.runningIds.has(id))
		this.macros.runningIds = nextSet
		return changed
	}

	/** Applies the `auto_switch` block of `GET /api/v1/state` (voice-activity director). */
	applyAutoSwitchSnapshot(raw) {
		this.autoSwitch = {
			present: true,
			enabled: Boolean(raw?.config?.enabled),
			status: typeof raw?.status === 'string' ? raw.status : 'Disabled',
			switches: Number(raw?.switches_performed ?? 0) || 0,
		}
	}

	supportsMediaCues() {
		if (MEDIA_CUE_CAPABILITY_NAMES.some((cap) => this.capabilities.has(cap))) {
			return true
		}
		return MEDIA_CUE_FUNCTION_NAMES.some((fn) => this.functionNames.has(fn))
	}

	/**
	 * Resolves an input by UUID, 1-based slot number, `'0'` (Main preview), `'-1'` (Main program),
	 * or title.
	 */
	resolveInput(selector, mixIndex = 0) {
		if (selector === undefined || selector === null) return null
		const raw = String(selector).trim()
		const mix = this.mixes[mixIndex] ?? this.mixes[0]
		if (raw === '' || raw === '0') {
			return mix.preview ? this.inputsById.get(mix.preview) ?? null : null
		}
		if (raw === '-1') {
			return mix.program ? this.inputsById.get(mix.program) ?? null : null
		}
		if (this.inputsById.has(raw)) {
			return this.inputsById.get(raw)
		}
		if (/^[1-9]\d*$/.test(raw)) {
			const slot = Number.parseInt(raw, 10)
			if (this.inputsBySlot.has(slot)) {
				return this.inputsBySlot.get(slot)
			}
		}
		const exact = this.inputs.find((inp) => inp.title === raw || inp.shortTitle === raw)
		if (exact) return exact
		const lower = raw.toLowerCase()
		return (
			this.inputs.find(
				(inp) => inp.title.toLowerCase() === lower || inp.shortTitle.toLowerCase() === lower,
			) ?? null
		)
	}

	resolveRundownCue(selector) {
		if (!selector) return null
		const raw = String(selector).trim()
		const byId = this.rundown.cues.find((cue) => cue.id === raw)
		if (byId) return byId
		if (/^[1-9]\d*$/.test(raw)) {
			const idx = Number.parseInt(raw, 10) - 1
			return this.rundown.cues[idx] ?? null
		}
		return null
	}

	resolveMediaCue(inputSelector, label) {
		const input = this.resolveInput(inputSelector)
		if (!input) return null
		const entry = activePlaylistEntry(input)
		const cues = entry ? (Array.isArray(entry.cues) ? entry.cues : []) : input.playback.cues
		return cues.find((cue) => cue.label?.trim() === label) ?? null
	}

	redactTitle(title) {
		return redactSecrets(title, this.auth)
	}

	getInputChoices({ includeSpecial = false } = {}) {
		const choices = []
		if (includeSpecial) {
			choices.push(
				{ id: '0', label: 'Current Preview (0)' },
				{ id: '-1', label: 'Current Program (-1)' },
			)
		}
		for (const input of this.inputs) {
			choices.push({
				id: input.id,
				label: `${input.slot}: ${this.redactTitle(input.title)}`,
			})
		}
		if (choices.length === 0) {
			choices.push({ id: '1', label: 'Input 1 (Slot 1)' })
		}
		return choices
	}

	getDataSourceChoices() {
		if (this.dataSources.length === 0) {
			return [{ id: '', label: '(No data sources loaded)' }]
		}
		return this.dataSources.map((src) => ({
			id: src.id,
			label: src.name || src.id,
		}))
	}

	getRundownCueChoices({ includeArmedNext = false } = {}) {
		const choices = []
		if (includeArmedNext) {
			choices.push({ id: '', label: 'Currently Armed Next Cue' })
		}
		this.rundown.cues.forEach((cue, index) => {
			choices.push({
				id: cue.id,
				label: `${index + 1}: ${this.redactTitle(cue.title)}${cue.skipped ? ' (Skipped)' : ''}`,
			})
		})
		if (choices.length === 0) {
			choices.push({ id: '', label: '(No rundown cues)' })
		}
		return choices
	}

	/**
	 * Applies a full `StudioSnapshot` from `GET /api/v1/state`.
	 * Returns `{ structureChanged: boolean }` indicating whether dynamic dropdown choices changed.
	 */
	applySnapshot(snapshot) {
		if (!snapshot || typeof snapshot !== 'object') return { structureChanged: false }

		const prevInputSig = this.inputs.map((i) => `${i.id}:${i.slot}:${i.title}`).join('|')
		const prevDataSig = this.dataSources.map((d) => `${d.id}:${d.name}`).join('|')
		const prevCueSig = this.rundown.cues.map((c) => `${c.id}:${c.title}:${c.skipped}`).join('|')

		this.revision = snapshot.revision ?? this.revision
		this.clockUs = Number(snapshot.clock_us ?? this.clockUs)

		const rawInputs = Array.isArray(snapshot.inputs) ? snapshot.inputs : []
		const inputs = rawInputs
			.map((raw, idx) => {
				const slot = Number(raw.slot ?? idx + 1)
				const audioRaw = raw.audio ?? {}
				const playbackRaw = raw.playback ?? {}
				return {
					id: String(raw.id),
					slot,
					title: String(raw.title ?? `Input ${slot}`),
					shortTitle: String(raw.short_title ?? raw.title ?? `Input ${slot}`),
					source: raw.source ?? null,
					playback: {
						state: String(playbackRaw.state ?? 'Paused'),
						playing: String(playbackRaw.state ?? '') === 'Running',
						position_ms: Number(playbackRaw.position_ms ?? 0),
						duration_ms: Number(playbackRaw.duration_ms ?? 0),
						loop_enabled: Boolean(playbackRaw.loop_enabled),
						mark_in_ms: playbackRaw.mark_in_ms ?? null,
						mark_out_ms: playbackRaw.mark_out_ms ?? null,
						skip_segments: Array.isArray(playbackRaw.skip_segments) ? playbackRaw.skip_segments : [],
						cues: Array.isArray(playbackRaw.cues) ? playbackRaw.cues : [],
						active_playlist_index: playbackRaw.active_playlist_index ?? null,
					},
					audio: {
						hasAudio: audioRaw.has_audio !== false,
						volume: Number(audioRaw.volume ?? 100),
						muted: Boolean(audioRaw.muted),
						solo: Boolean(audioRaw.solo),
						autoMix: Boolean(audioRaw.auto_mix),
						buses: parseAudioBusRouting(audioRaw.buses),
						effectiveOnAir: Boolean(audioRaw.effective_on_air),
					},
					ptzEnabled: Boolean(raw.ptz?.enabled),
				}
			})
			.sort((a, b) => a.slot - b.slot)

		this.inputs = inputs
		this.inputsById = new Map(inputs.map((inp) => [inp.id, inp]))
		this.inputsBySlot = new Map(inputs.map((inp) => [inp.slot, inp]))

		this.dataSources = Array.isArray(snapshot.data_sources)
			? snapshot.data_sources.map((src) => ({
					id: String(src.id),
					name: String(src.name ?? src.id),
					rowCount: Number(src.row_count ?? 0),
				}))
			: []

		if (Array.isArray(snapshot.mixes)) {
			for (let i = 0; i < 4; i++) {
				const rawMix = snapshot.mixes[i]
				if (!rawMix) continue
				this.mixes[i] = {
					index: i,
					program: rawMix.program ? String(rawMix.program) : null,
					preview: rawMix.preview ? String(rawMix.preview) : null,
					fadeToBlack: Boolean(rawMix.fade_to_black?.active),
				}
			}
		}

		if (Array.isArray(snapshot.overlays)) {
			for (let i = 0; i < this.overlays.length; i++) {
				const rawOv = snapshot.overlays[i]
				const st = String(rawOv?.state ?? 'Off')
				const active = st === 'OnAir' || st === 'TransitionIn' || st === 'TransitionOut'
				this.overlays[i] = {
					channel: i + 1,
					state: st,
					active,
					previewing: st === 'Previewing',
					input: rawOv?.input ? String(rawOv.input) : null,
				}
			}
		}

		// TCP is authoritative for transition participants and visible layers.
		if (!this.hasTcpTally) this.seedMainTallyFromSnapshot()

		// Dynamic input slots (sparse map keyed "1".."4" or array)
		const dynRaw = snapshot.dynamic_slots?.inputs
		this.dynamicInputs = [null, null, null, null]
		if (Array.isArray(dynRaw)) {
			for (let i = 0; i < 4; i++) {
				this.dynamicInputs[i] = dynRaw[i] ? String(dynRaw[i]) : null
			}
		} else if (dynRaw && typeof dynRaw === 'object') {
			for (let i = 0; i < 4; i++) {
				const val = dynRaw[String(i + 1)]
				this.dynamicInputs[i] = val ? String(val) : null
			}
		}

		// Audio buses
		// Default-valued broadcast controls are omitted from v1 snapshots.
		this.duckingEnabled = Boolean(snapshot.audio?.ducking?.enabled)
		this.loudnessTarget = snapshot.audio?.loudness_target?.target_lufs ?? -14
		if (Array.isArray(snapshot.audio?.buses)) {
			const keys = ['Master', 'A', 'B', 'C', 'D', 'E', 'F', 'G']
			for (let i = 0; i < keys.length; i++) {
				const rawBus = snapshot.audio.buses[i]
				if (!rawBus) continue
				const key = keys[i]
				this.audio[key] = {
					id: String(rawBus.id ?? key),
					name: String(rawBus.name ?? (key === 'Master' ? 'Master' : `Bus ${key}`)),
					volume: Number(rawBus.volume ?? 100),
					muted: Boolean(rawBus.muted),
					solo: Boolean(rawBus.solo),
				}
			}
		}
		if (snapshot.audio?.headphones) {
			this.audio.headphonesMuted = Boolean(snapshot.audio.headphones.muted)
		}

		// Outputs
		const out = snapshot.outputs ?? {}
		this.outputs.dualCanvas = {
			enabled: Boolean(out.dual_canvas?.enabled),
			safeArea: out.dual_canvas?.safe_area ?? 'None',
			program: out.dual_canvas?.program_input ?? '',
		}
		if (out.recording) {
			this.outputs.recording = {
				active: Boolean(out.recording.active),
				paused: Boolean(out.recording.paused),
				elapsedMs: Number(out.recording.elapsed_ms ?? 0),
			}
		}
		if (Array.isArray(out.streaming?.channels)) {
			const channels = [0, 1, 2].map((i) => {
				const ch = out.streaming.channels[i] ?? {}
				return {
					channel: Number(ch.channel ?? i + 1),
					status: parseStreamStatus(ch.status),
					elapsedMs: Number(ch.elapsed_ms ?? 0),
				}
			})
			this.outputs.streaming = {
				anyActive: channels.some((c) => c.status.isActive),
				channels,
			}
		}
		if (out.external) {
			this.outputs.external = {
				active: Boolean(out.external.active),
				elapsedMs: Number(out.external.elapsed_ms ?? 0),
			}
		}
		if (out.iso_recorder) {
			this.outputs.isoRecorder = {
				active: Boolean(out.iso_recorder.active),
				elapsedMs: Number(out.iso_recorder.elapsed_ms ?? 0),
			}
		}
		if (out.fullscreen) {
			const output1 = Boolean(out.fullscreen.active)
			const output2 = Boolean(out.fullscreen.output_2_active)
			this.outputs.fullscreen = {
				output1,
				output2,
				combined: output1 || output2,
			}
		}
		if (snapshot.captions && typeof snapshot.captions === 'object') {
			const captions = snapshot.captions
			this.captions = {
				enabled: Boolean(captions.config?.enabled),
				liveText: Array.isArray(captions.runtime?.active_lines)
					? captions.runtime.active_lines.map(String).join(' ')
					: String(captions.runtime?.interim_text ?? ''),
			}
		}

		// Replay
		if (snapshot.replay) {
			const rawCh = Array.isArray(snapshot.replay.channels) ? snapshot.replay.channels : []
			const channels = [0, 1].map((i) => {
				const ch = rawCh[i] ?? {}
				return {
					channel: i === 0 ? 'a' : 'b',
					playing: Boolean(ch.playing),
					speed: Number(ch.speed ?? 1),
					activeCamera: Number(ch.active_camera ?? 0),
				}
			})
			this.replay = {
				recording: Boolean(snapshot.replay.recording),
				selectedChannel: String(snapshot.replay.selected_channel ?? 'a').toLowerCase(),
				selectedBank: Number(snapshot.replay.selected_bank ?? 0),
				channels,
				eventsCount: Array.isArray(snapshot.replay.events) ? snapshot.replay.events.length : 0,
			}
		}

		// Optional v1.2.0 Rundown state
		if (snapshot.rundown && typeof snapshot.rundown === 'object') {
			this.applyRundownSnapshot(snapshot.rundown)
		}

		// Optional v1.5.0 voice auto-switch state
		if (snapshot.auto_switch && typeof snapshot.auto_switch === 'object') {
			this.applyAutoSwitchSnapshot(snapshot.auto_switch)
		}

		const prevMacroSig = this.macros.list.map((m) => `${m.id}:${m.name}`).join('|')
		// Optional v1.6.0 automation macros state (absent when preset has no automation)
		if (snapshot.automation && typeof snapshot.automation === 'object') {
			this.applyMacrosSnapshot(snapshot.automation)
		} else {
			this.macros.list = []
			this.macros.runningIds = new Set()
		}

		const nextInputSig = this.inputs.map((i) => `${i.id}:${i.slot}:${i.title}`).join('|')
		const nextDataSig = this.dataSources.map((d) => `${d.id}:${d.name}`).join('|')
		const nextCueSig = this.rundown.cues.map((c) => `${c.id}:${c.title}:${c.skipped}`).join('|')
		const nextMacroSig = this.macros.list.map((m) => `${m.id}:${m.name}`).join('|')

		return {
			structureChanged:
				prevInputSig !== nextInputSig || prevDataSig !== nextDataSig || prevCueSig !== nextCueSig || prevMacroSig !== nextMacroSig,
		}
	}

	seedMainTallyFromSnapshot() {
		const programIds = new Set()
		const previewIds = new Set()
		if (this.mixes[0].program) programIds.add(this.mixes[0].program)
		if (this.mixes[0].preview) previewIds.add(this.mixes[0].preview)
		for (const ov of this.overlays) {
			if (ov.active && ov.input) programIds.add(ov.input)
			else if (ov.previewing && ov.input) previewIds.add(ov.input)
		}
		this.tallyBySlot = new Map()
		for (const input of this.inputs) {
			if (programIds.has(input.id)) this.tallyBySlot.set(input.slot, '1')
			else if (previewIds.has(input.id)) this.tallyBySlot.set(input.slot, '2')
			else this.tallyBySlot.set(input.slot, '0')
		}
	}

	applyRundownSnapshot(raw) {
		const definition = raw.definition ?? raw
		const cues = Array.isArray(definition.cues)
			? definition.cues.map((cue) => ({
					id: String(cue.id),
					title: String(cue.title ?? ''),
					plannedDurationMs: Number(cue.planned_duration_ms ?? 0),
					skipped: Boolean(cue.skipped),
					advanceMode: String(cue.advance_mode ?? 'Manual'),
				}))
			: []

		const status = normalizeRundownStatus(raw.status ?? raw.execution_status ?? raw.state)
		const activeCueId = raw.active_cue_id ? String(raw.active_cue_id) : null
		const nextCueRaw = raw.next_cue_id ?? raw.armed_next_cue_id ?? raw.armed_cue_id ?? null
		const nextCueId = nextCueRaw ? String(nextCueRaw) : status === 'Idle' ? cues.find((cue) => !cue.skipped)?.id ?? null : null

		const activeCue = activeCueId ? cues.find((c) => c.id === activeCueId) ?? null : null
		const cueElapsedMs = Number(raw.cue_elapsed_ms ?? 0)
		let cueRemainingMs = null
		if (raw.cue_remaining_ms !== undefined && raw.cue_remaining_ms !== null) {
			cueRemainingMs = Number(raw.cue_remaining_ms)
		} else if (activeCue && activeCue.plannedDurationMs > 0) {
			cueRemainingMs = activeCue.plannedDurationMs - cueElapsedMs
		}

		const showPlannedMs =
			raw.show_planned_ms !== undefined && raw.show_planned_ms !== null
				? Number(raw.show_planned_ms)
				: cues.reduce((sum, cue) => sum + (cue.skipped ? 0 : cue.plannedDurationMs), 0)
		const showElapsedMs = Number(raw.show_elapsed_ms ?? 0)
		const showVarianceMs = Number(raw.show_variance_ms ?? 0)
		const overtime =
			raw.overtime !== undefined ? Boolean(raw.overtime) : cueRemainingMs !== null && cueRemainingMs < 0
		const fault =
			Boolean(raw.fault ?? raw.last_fault ?? raw.fault_message ?? false) ||
			cues.some((cue) => !cue.skipped && Object.hasOwn(raw.cue_faults ?? {}, cue.id))

		this.rundown = {
			present: true,
			name: String(definition.name ?? ''),
			status,
			autoAdvanceEnabled: Boolean(definition.auto_advance_enabled),
			activeCueId,
			nextCueId,
			cueElapsedMs,
			cueRemainingMs,
			showPlannedMs,
			showElapsedMs,
			showVarianceMs,
			overtime,
			fault,
			cues,
		}
	}

	/**
	 * Applies `GET /api/v1/diagnostics` telemetry (virtual camera + cached preflight).
	 */
	applyDiagnostics(diag) {
		if (!diag || typeof diag !== 'object') return
		if (typeof diag.virtual_camera_active === 'boolean') {
			this.outputs.virtualCamera.active = diag.virtual_camera_active
		}
		if (typeof diag.recording_active === 'boolean' && this.revision === null) {
			this.outputs.recording.active = diag.recording_active
		}
		if (typeof diag.iso_active === 'boolean' && this.revision === null) {
			this.outputs.isoRecorder.active = diag.iso_active
		}
		if (typeof diag.replay_recording === 'boolean' && this.revision === null) {
			this.replay.recording = diag.replay_recording
		}
		if (diag.preflight && typeof diag.preflight === 'object') {
			this.preflight = {
				revision: diag.preflight.revision ?? null,
				freshness: String(diag.preflight.freshness ?? 'unchecked').toLowerCase(),
				checks: Array.isArray(diag.preflight.checks) ? diag.preflight.checks : [],
				worstSeverity: computePreflightSeverity(diag.preflight),
			}
		}
	}

	/**
	 * Applies a TCP `TALLY OK <digits>` frame.
	 */
	applyTally(digits) {
		const str = String(digits ?? '')
		const nextMap = new Map()
		for (let i = 0; i < str.length; i++) {
			nextMap.set(i + 1, str[i])
		}
		const prevLength = this.tallyBySlot.size
		this.tallyBySlot = nextMap
		this.hasTcpTally = true
		const needsHttpRefresh = str.length !== this.inputs.length || str.length !== prevLength
		return {
			changed: true,
			feedbackIds: ['input_tally'],
			needsHttpRefresh,
		}
	}

	/**
	 * Applies an incremental TCP `ACTS OK <name> [slot] <value>` update.
	 */
	applyActivator(name, slot, value) {
		const isTrue = value === '1'
		const numeric = Number.parseFloat(value)

		// Per-input activators
		if (slot !== null && slot !== undefined) {
			const input = this.inputsBySlot.get(slot)
			if (!input) {
				return { changed: false, feedbackIds: [], needsHttpRefresh: true }
			}

			// Program / Preview across Main and Mix 2..4
			const mixProgramMatch = /^Input(?:Mix([2-4]))?$/.exec(name)
			if (mixProgramMatch) {
				const mixIdx = mixProgramMatch[1] ? Number.parseInt(mixProgramMatch[1], 10) - 1 : 0
				if (isTrue) {
					this.mixes[mixIdx].program = input.id
				} else if (this.mixes[mixIdx].program === input.id) {
					this.mixes[mixIdx].program = null
				}
				return {
					changed: true,
					feedbackIds: ['input_tally'],
					needsHttpRefresh: mixIdx === 0 && input.playback.duration_ms > 0,
				}
			}

			const mixPreviewMatch = /^InputPreview(?:Mix([2-4]))?$/.exec(name)
			if (mixPreviewMatch) {
				const mixIdx = mixPreviewMatch[1] ? Number.parseInt(mixPreviewMatch[1], 10) - 1 : 0
				if (isTrue) {
					this.mixes[mixIdx].preview = input.id
				} else if (this.mixes[mixIdx].preview === input.id) {
					this.mixes[mixIdx].preview = null
				}
				return { changed: true, feedbackIds: ['input_tally'], needsHttpRefresh: false }
			}

			const dynMatch = /^InputDynamic([1-4])$/.exec(name)
			if (dynMatch) {
				const dynIdx = Number.parseInt(dynMatch[1], 10) - 1
				if (isTrue) this.dynamicInputs[dynIdx] = input.id
				else if (this.dynamicInputs[dynIdx] === input.id) this.dynamicInputs[dynIdx] = null
				return { changed: true, feedbackIds: [], needsHttpRefresh: false }
			}

			if (name === 'InputPlaying') {
				input.playback.playing = isTrue
				input.playback.state = isTrue ? 'Running' : 'Paused'
				return { changed: true, feedbackIds: ['media_playing'], needsHttpRefresh: false }
			}
			if (name === 'InputAudio') {
				input.audio.muted = !isTrue
				return { changed: true, feedbackIds: ['audio_input_state'], needsHttpRefresh: false }
			}
			if (name === 'InputAudioAuto') {
				input.audio.autoMix = isTrue
				return { changed: true, feedbackIds: ['audio_input_state'], needsHttpRefresh: false }
			}
			if (name === 'InputSolo') {
				input.audio.solo = isTrue
				return { changed: true, feedbackIds: ['audio_input_state'], needsHttpRefresh: false }
			}
			if (name === 'InputVolume' && Number.isFinite(numeric)) {
				input.audio.volume = Math.max(0, Math.min(100, numeric * 100))
				return { changed: true, feedbackIds: [], needsHttpRefresh: false }
			}
			if (name === 'InputMasterAudio') {
				input.audio.buses.M = isTrue
				return { changed: true, feedbackIds: ['audio_input_state'], needsHttpRefresh: false }
			}
			const busRouteMatch = /^InputBus([A-G])Audio$/.exec(name)
			if (busRouteMatch) {
				input.audio.buses[busRouteMatch[1]] = isTrue
				return { changed: true, feedbackIds: ['audio_input_state'], needsHttpRefresh: false }
			}
			const ovInputMatch = /^Overlay([1-8])$/.exec(name)
			if (ovInputMatch) {
				const ov = this.overlays[Number.parseInt(ovInputMatch[1], 10) - 1]
				if (isTrue) {
					ov.active = true
					ov.previewing = false
					ov.state = 'OnAir'
					ov.input = input.id
				} else if (ov.input === input.id) {
					ov.active = false
					ov.state = 'Off'
					ov.input = null
				}
				return { changed: true, feedbackIds: ['overlay_state'], needsHttpRefresh: true }
			}
			return { changed: false, feedbackIds: [], needsHttpRefresh: false }
		}

		// Global activators
		const ovAnyMatch = /^Overlay([1-8])Any$/.exec(name)
		if (ovAnyMatch) {
			const ov = this.overlays[Number.parseInt(ovAnyMatch[1], 10) - 1]
			ov.active = isTrue
			if (!isTrue && !ov.previewing) {
				ov.state = 'Off'
				ov.input = null
			}
			return { changed: true, feedbackIds: ['overlay_state'], needsHttpRefresh: true }
		}

		switch (name) {
			case 'FadeToBlack':
				this.mixes[0].fadeToBlack = isTrue
				return { changed: true, feedbackIds: ['fade_to_black'], needsHttpRefresh: false }
			case 'Recording':
				this.outputs.recording.active = isTrue
				if (!isTrue) this.outputs.recording.paused = false
				return { changed: true, feedbackIds: ['recording_state'], needsHttpRefresh: true }
			case 'Streaming':
				this.outputs.streaming.anyActive = isTrue
				return { changed: true, feedbackIds: ['streaming_state'], needsHttpRefresh: true }
			case 'External':
				this.outputs.external.active = isTrue
				return { changed: true, feedbackIds: ['external_output_active'], needsHttpRefresh: true }
			case 'MultiCorder':
				this.outputs.isoRecorder.active = isTrue
				return { changed: true, feedbackIds: ['iso_recorder_active'], needsHttpRefresh: false }
			case 'Fullscreen':
				this.outputs.fullscreen.combined = isTrue
				if (!isTrue) {
					this.outputs.fullscreen.output1 = false
					this.outputs.fullscreen.output2 = false
				}
				// Separate Fullscreen 1 vs 2 flags are only available over HTTP /api/v1/state.
				return { changed: true, feedbackIds: ['fullscreen_active'], needsHttpRefresh: true }
			case 'MasterHeadphones':
				this.audio.headphonesMuted = !isTrue
				return { changed: true, feedbackIds: [], needsHttpRefresh: false }
			case 'MasterAudio':
				this.audio.Master.muted = !isTrue
				return { changed: true, feedbackIds: ['audio_bus_state'], needsHttpRefresh: false }
			case 'MasterVolume':
				if (Number.isFinite(numeric)) {
					this.audio.Master.volume = Math.max(0, Math.min(100, numeric * 100))
				}
				return { changed: true, feedbackIds: [], needsHttpRefresh: false }
			// Optional v1.2.0 Rundown activators
			case 'RundownActive':
				this.rundown.present = true
				if (!isTrue) this.rundown.status = 'Idle'
				else if (this.rundown.status === 'Idle') this.rundown.status = 'Running'
				return {
					changed: true,
					feedbackIds: ['rundown_state', 'rundown_cue_state'],
					needsHttpRefresh: true,
				}
			case 'RundownHold':
				this.rundown.present = true
				if (isTrue) this.rundown.status = 'Held'
				else if (this.rundown.status === 'Held') this.rundown.status = 'Running'
				return { changed: true, feedbackIds: ['rundown_state'], needsHttpRefresh: true }
			case 'RundownAutoAdvance':
				this.rundown.present = true
				this.rundown.autoAdvanceEnabled = isTrue
				return { changed: true, feedbackIds: ['rundown_state'], needsHttpRefresh: false }
			case 'RundownOvertime':
				this.rundown.present = true
				this.rundown.overtime = isTrue
				return { changed: true, feedbackIds: ['rundown_state'], needsHttpRefresh: true }
			case 'RundownFault':
				this.rundown.present = true
				this.rundown.fault = isTrue
				return { changed: true, feedbackIds: ['rundown_state'], needsHttpRefresh: true }
			default:
				break
		}

		const busAudioMatch = /^Bus([A-G])Audio$/.exec(name)
		if (busAudioMatch) {
			this.audio[busAudioMatch[1]].muted = !isTrue
			return { changed: true, feedbackIds: ['audio_bus_state'], needsHttpRefresh: false }
		}
		const busSoloMatch = /^Bus([A-G])Solo$/.exec(name)
		if (busSoloMatch) {
			this.audio[busSoloMatch[1]].solo = isTrue
			return { changed: true, feedbackIds: ['audio_bus_state'], needsHttpRefresh: false }
		}
		const busVolMatch = /^Bus([A-G])Volume$/.exec(name)
		if (busVolMatch && Number.isFinite(numeric)) {
			this.audio[busVolMatch[1]].volume = Math.max(0, Math.min(100, numeric * 100))
			return { changed: true, feedbackIds: [], needsHttpRefresh: false }
		}

		return { changed: false, feedbackIds: [], needsHttpRefresh: false }
	}

	/**
	 * True when any running studio timer benefits from bounded conditional HTTP refreshes.
	 */
	hasActiveTimers() {
		if (this.outputs.recording.active && !this.outputs.recording.paused) return true
		if (this.outputs.streaming.anyActive) return true
		if (this.replay.recording || this.replay.channels.some((c) => c.playing)) return true
		if (this.rundown.status === 'Running' || this.rundown.status === 'Held') return true
		const mainProgram = this.mixes[0].program ? this.inputsById.get(this.mixes[0].program) : null
		if (mainProgram && mainProgram.playback.playing && mainProgram.playback.duration_ms > 0) {
			return true
		}
		return false
	}

	/**
	 * Helper for checking if an input is routed to a given bus (`'M'` or `'A'..'G'`).
	 */
	inputRoutesToBus(input, token) {
		if (!input || !AUDIO_BUS_TOKENS.includes(token)) return false
		return Boolean(input.audio.buses[token])
	}
}
