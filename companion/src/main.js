/**
 * Bitfocus Companion API 2.x (ESM) entrypoint for OpenMix Studio.
 * Exports the `InstanceBase` subclass as `default` and `UpgradeScripts` as a named export.
 */

import { InstanceBase, InstanceStatus } from '@companion-module/base'

import { getConfigFields } from './config.js'
import { STATUS } from './constants.js'
import { OpenMixController } from './controller.js'

const STATUS_MAP = Object.freeze({
	[STATUS.Ok]: InstanceStatus.Ok,
	[STATUS.Connecting]: InstanceStatus.Connecting,
	[STATUS.Disconnected]: InstanceStatus.Disconnected,
	[STATUS.ConnectionFailure]: InstanceStatus.ConnectionFailure,
	[STATUS.BadConfig]: InstanceStatus.BadConfig,
	[STATUS.AuthenticationFailure]: InstanceStatus.AuthenticationFailure,
	[STATUS.UnknownWarning]: InstanceStatus.UnknownWarning,
})

export default class OpenMixInstance extends InstanceBase {
	constructor(internal) {
		super(internal)
		this.controller = new OpenMixController({
			log: (level, message) => this.log(level, message),
			updateStatus: (status, message) =>
				this.updateStatus(STATUS_MAP[status] ?? InstanceStatus.UnknownError, message),
			setActionDefinitions: (actions) => this.setActionDefinitions(actions),
			setFeedbackDefinitions: (feedbacks) => this.setFeedbackDefinitions(feedbacks),
			setVariableDefinitions: (variables) => this.setVariableDefinitions(variables),
			setVariableValues: (values) => this.setVariableValues(values),
			setPresetDefinitions: (structure, presets) => this.setPresetDefinitions(structure, presets),
			checkAllFeedbacks: () => this.checkAllFeedbacks(),
			checkFeedbacks: (...ids) => this.checkFeedbacks(...ids),
		})
	}

	async init(config, _isFirstInit, secrets) {
		await this.controller.configure(config, secrets)
	}

	async configUpdated(config, secrets) {
		await this.controller.configure(config, secrets)
	}

	async destroy() {
		this.controller.destroy()
	}

	getConfigFields() {
		return getConfigFields()
	}
}

export const UpgradeScripts = []
