import { Rpc } from '@opencode/plugin/rpc'

export const AtuinInterruptRpc = Rpc.define({
  id: 'atuin-interrupt',
  methods: {
    control: {
      input: {
        type: 'object',
        properties: {
          sessionID: { type: 'string' },
          action: { type: 'string', enum: ['on', 'off', 'status'] },
        },
        required: ['action'],
        additionalProperties: false,
      },
      output: {
        type: 'object',
        properties: {
          enabled: { type: 'boolean' },
          text: { type: 'string' },
        },
        required: ['enabled', 'text'],
        additionalProperties: false,
      },
    },
  },
  events: {
    toast: {
      schema: {
        type: 'object',
        properties: {
          sessionID: { type: 'string' },
          text: { type: 'string' },
        },
        required: ['sessionID', 'text'],
        additionalProperties: false,
      },
    },
  },
})
