export type Email = string

declare module 'claude-code' {
  interface PluginState {
    'credit-recorder': { email: Email }
  }
}
