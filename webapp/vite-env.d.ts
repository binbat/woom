/// <reference types="vite/client" />

declare const __WOOM_VERSION__: string

// https://github.com/pmndrs/jotai/pull/605
interface SymbolConstructor {
  readonly observable: symbol
}
