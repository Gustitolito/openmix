/**
 * OpenMix TCP Tally & Activators client (`:8099`).
 * Implements line-delimited framing, banner check, AUTH, SUBSCRIBE TALLY, and SUBSCRIBE ACTS.
 */

import { EventEmitter } from 'node:events'
import net from 'node:net'

import { DEFAULT_REQUEST_TIMEOUT_MS, MAX_TCP_LINE_BYTES } from './constants.js'
import { buildTcpAuthCredential, redactSecrets } from './config.js'

const POSITIVE_INT_RE = /^[1-9]\d*$/

/**
 * Parses a single CRLF/LF-stripped TCP response line from OpenMix `:8099`.
 */
export function parseTcpLine(rawLine) {
	const line = String(rawLine ?? '').replace(/[\r\n]+$/, '')
	if (!line) return { type: 'empty' }

	if (line === 'AUTH OK') {
		return { type: 'auth_ok' }
	}
	if (line === 'QUIT OK') {
		return { type: 'quit_ok' }
	}
	if (line.startsWith('VERSION OK ')) {
		return { type: 'version_ok', banner: line.slice('VERSION OK '.length) }
	}
	if (line === 'SUBSCRIBE OK TALLY') {
		return { type: 'subscribe_ok', topic: 'TALLY' }
	}
	if (line === 'SUBSCRIBE OK ACTS') {
		return { type: 'subscribe_ok', topic: 'ACTS' }
	}
	if (line === 'UNSUBSCRIBE OK TALLY') {
		return { type: 'unsubscribe_ok', topic: 'TALLY' }
	}
	if (line === 'UNSUBSCRIBE OK ACTS') {
		return { type: 'unsubscribe_ok', topic: 'ACTS' }
	}
	if (line === 'TALLY OK' || line.startsWith('TALLY OK ')) {
		const digits = line.length > 'TALLY OK '.length ? line.slice('TALLY OK '.length) : ''
		return { type: 'tally', digits }
	}
	if (line.startsWith('ACTS OK ')) {
		const rest = line.slice('ACTS OK '.length).trim()
		const parts = rest.split(/\s+/)
		if (parts.length === 2) {
			return {
				type: 'activator',
				name: parts[0],
				slot: null,
				value: parts[1],
			}
		}
		if (parts.length === 3 && POSITIVE_INT_RE.test(parts[1])) {
			return {
				type: 'activator',
				name: parts[0],
				slot: Number.parseInt(parts[1], 10),
				value: parts[2],
			}
		}
		return { type: 'malformed', raw: line }
	}
	if (line.startsWith('ER ')) {
		return { type: 'error', verb: null, reason: line.slice(3) }
	}
	const verbErrorMatch = /^([A-Z]+)\s+ER(?:\s+(.*))?$/i.exec(line)
	if (verbErrorMatch) {
		return {
			type: 'error',
			verb: verbErrorMatch[1].toUpperCase(),
			reason: verbErrorMatch[2] ?? '',
		}
	}
	return { type: 'unknown', raw: line }
}

/**
 * Returns true if a parsed TCP error indicates authentication failure / missing auth.
 */
export function isTcpAuthError(parsed) {
	if (!parsed || parsed.type !== 'error') return false
	if (parsed.verb === 'AUTH') return true
	const reason = String(parsed.reason ?? '').toLowerCase()
	return reason.includes('authentication required') || reason.includes('invalid credentials')
}

export class OpenMixTcpClient extends EventEmitter {
	constructor(config) {
		super()
		this.host = config.host.replace(/^\[|\]$/g, '')
		this.port = config.tcpPort
		this.auth = config.auth
		this.handshakeTimeoutMs = config.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS

		this.socket = null
		this.buffer = ''
		this.stage = 'idle'
		this.ready = false
		this.closing = false
		this.handshakeTimer = null
	}

	/**
	 * Opens the TCP socket and performs:
	 * 1. `VERSION OK ...` banner validation
	 * 2. `AUTH <credential>` (when configured)
	 * 3. `SUBSCRIBE TALLY` (receiving `SUBSCRIBE OK TALLY` + initial `TALLY OK <digits>`)
	 * 4. `SUBSCRIBE ACTS` (receiving `SUBSCRIBE OK ACTS`)
	 */
	connect() {
		this.close({ sendQuit: false })
		this.closing = false
		this.ready = false
		this.buffer = ''
		this.stage = 'awaiting_banner'

		const socket = net.createConnection({ host: this.host, port: this.port })
		this.socket = socket
		socket.setNoDelay(true)
		socket.setEncoding('utf8')

		this.armHandshakeTimer()

		socket.on('data', (chunk) => {
			this.handleChunk(chunk)
		})

		socket.on('error', (err) => {
			if (this.closing) return
			this.clearHandshakeTimer()
			const message = redactSecrets(err?.message ?? String(err), this.auth)
			this.emit('transport_error', new Error(message))
		})

		socket.on('close', () => {
			this.clearHandshakeTimer()
			const wasClosing = this.closing
			this.socket = null
			this.ready = false
			this.stage = 'closed'
			if (!wasClosing) {
				this.emit('disconnected')
			}
		})
	}

	armHandshakeTimer() {
		this.clearHandshakeTimer()
		this.handshakeTimer = setTimeout(() => {
			if (this.closing || this.ready) return
			const err = new Error(`TCP handshake timed out at stage '${this.stage}'`)
			this.emit('transport_error', err)
			this.close({ sendQuit: false })
		}, this.handshakeTimeoutMs)
	}

	clearHandshakeTimer() {
		if (this.handshakeTimer) {
			clearTimeout(this.handshakeTimer)
			this.handshakeTimer = null
		}
	}

	sendLine(line) {
		if (!this.socket || this.socket.destroyed || !this.socket.writable) return false
		this.socket.write(`${line}\r\n`, 'utf8')
		return true
	}

	/**
	 * Queries a single activator explicitly (`ACTS <name> [slot]`).
	 */
	queryActivator(name, slot = null) {
		if (!this.ready) return false
		if (slot !== null && slot !== undefined) {
			return this.sendLine(`ACTS ${name} ${slot}`)
		}
		return this.sendLine(`ACTS ${name}`)
	}

	handleChunk(chunk) {
		if (this.closing) return
		this.buffer += chunk
		if (Buffer.byteLength(this.buffer, 'utf8') > MAX_TCP_LINE_BYTES + 2) {
			this.emit('transport_error', new Error('TCP line exceeded maximum length'))
			this.close({ sendQuit: false })
			return
		}

		let newlineIdx = this.buffer.indexOf('\n')
		while (newlineIdx !== -1) {
			const rawLine = this.buffer.slice(0, newlineIdx)
			this.buffer = this.buffer.slice(newlineIdx + 1)
			this.handleLine(rawLine)
			if (this.closing) return
			newlineIdx = this.buffer.indexOf('\n')
		}
	}

	handleLine(rawLine) {
		const parsed = parseTcpLine(rawLine)
		if (parsed.type === 'empty') return

		if (parsed.type === 'error') {
			if (isTcpAuthError(parsed)) {
				this.clearHandshakeTimer()
				const reason = redactSecrets(parsed.reason || 'Authentication failed', this.auth)
				this.closing = true
				if (this.socket && !this.socket.destroyed) {
					this.socket.destroy()
				}
				this.socket = null
				this.ready = false
				this.stage = 'auth_failed'
				this.emit('auth_error', new Error(reason))
				return
			}
			const reason = redactSecrets(
				parsed.verb ? `${parsed.verb} ER ${parsed.reason}` : `ER ${parsed.reason}`,
				this.auth,
			)
			this.emit('protocol_error', new Error(reason))
			return
		}

		if (this.stage === 'awaiting_banner') {
			if (parsed.type !== 'version_ok') {
				this.clearHandshakeTimer()
				this.emit('transport_error', new Error(`Unexpected TCP banner: ${redactSecrets(rawLine, this.auth)}`))
				this.close({ sendQuit: false })
				return
			}
			this.emit('banner', parsed.banner)
			const cred = buildTcpAuthCredential(this.auth)
			if (cred !== null) {
				this.stage = 'authenticating'
				this.sendLine(`AUTH ${cred}`)
			} else {
				this.stage = 'subscribing_tally'
				this.sendLine('SUBSCRIBE TALLY')
			}
			return
		}

		if (this.stage === 'authenticating') {
			if (parsed.type === 'auth_ok') {
				this.stage = 'subscribing_tally'
				this.sendLine('SUBSCRIBE TALLY')
				return
			}
			this.clearHandshakeTimer()
			this.emit('transport_error', new Error(`Unexpected TCP auth reply: ${redactSecrets(rawLine, this.auth)}`))
			this.close({ sendQuit: false })
			return
		}

		if (this.stage === 'subscribing_tally') {
			if (parsed.type === 'subscribe_ok' && parsed.topic === 'TALLY') {
				this.stage = 'subscribing_acts'
				this.sendLine('SUBSCRIBE ACTS')
				return
			}
		}

		if (this.stage === 'subscribing_acts') {
			if (parsed.type === 'tally') {
				this.emit('tally', parsed.digits)
				return
			}
			if (parsed.type === 'subscribe_ok' && parsed.topic === 'ACTS') {
				this.clearHandshakeTimer()
				this.stage = 'ready'
				this.ready = true
				this.emit('ready')
				return
			}
		}

		if (parsed.type === 'tally') {
			this.emit('tally', parsed.digits)
		} else if (parsed.type === 'activator') {
			this.emit('activator', {
				name: parsed.name,
				slot: parsed.slot,
				value: parsed.value,
			})
		} else if (parsed.type === 'quit_ok') {
			this.close({ sendQuit: false })
		}
	}

	/**
	 * Closes the TCP socket cleanly (optionally sending `QUIT` first).
	 */
	close({ sendQuit = true } = {}) {
		this.clearHandshakeTimer()
		this.closing = true
		this.ready = false
		if (this.socket) {
			const sock = this.socket
			this.socket = null
			try {
				if (sendQuit && !sock.destroyed && sock.writable) {
					sock.write('QUIT\r\n', 'utf8')
				}
			} catch {
				// Ignore write errors during shutdown
			}
			try {
				sock.destroy()
			} catch {
				// Ignore destroy errors
			}
		}
		this.stage = 'closed'
	}
}
