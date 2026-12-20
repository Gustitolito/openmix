// Started only by the Rust loopback fixture or a disposable local QA studio.
import assert from 'node:assert/strict'
import { setTimeout as wait } from 'node:timers/promises'
import { OpenMixController } from '../src/controller.js'
import { TestCompanionHost } from './mock-studio.js'

const [http, tcp, authMode] = process.argv.slice(2)
const host = new TestCompanionHost()
// Cargo can exercise the plain protocol client without an npm install. With
// the SDK installed, route all callbacks through the real InstanceBase too.
const runtime = await import('../src/main.js').catch(err => {
    if (err.code !== 'ERR_MODULE_NOT_FOUND' || !err.message.includes('@companion-module/base')) throw err
    return null
})
const instance = runtime && new runtime.default(Object.assign(host, {
    id: 'studio-test', label: 'OpenMix', _isInstanceContext: true, upgradeScripts: runtime.UpgradeScripts
}))
const controller = instance?.controller ?? new OpenMixController(host)
const credential = process.env.OPENMIX_API_TOKEN
assert.ok(credential)
async function expectVariable(name, value) {
    for (let i = 0; i < 80; ++i) {
        if (host.variableValues[name] === value) return
        await wait(50)
    }
    assert.equal(host.variableValues[name], value, name)
}
try {
    const configure = (config, secrets) => instance ? instance.init(config, true, secrets) : controller.configure(config, secrets)
    await configure({
        host: '127.0.0.1', httpPort: Number(http), tcpPort: Number(tcp), authMode,
        basicUsername: 'operator'
    }, authMode === 'bearer' ? { bearerToken: credential } : { basicPassword: credential })
    assert.equal(host.currentStatus, 'ok', JSON.stringify(host.statuses))
    await expectVariable('rundown_next_cue_title', 'Welcome')
    await host.runAction('rundown_go', {})
    await expectVariable('rundown_status', 'RUN')
    await expectVariable('rundown_live_cue_title', 'Welcome')
    await host.runAction('rundown_hold', { mode: 'RundownHoldOn' })
    await expectVariable('rundown_status', 'HOLD')
    await host.runAction('rundown_stop', {})
    await expectVariable('rundown_status', 'IDLE')
    assert.ok(Object.keys(host.presets).length > 0)
    assert.equal(JSON.stringify(host.logs).includes(credential), false)
    console.log('PASS', authMode, Object.keys(host.actions).length, 'actions', Object.keys(host.presets).length, 'presets')
} finally {
    controller.destroy()
}
