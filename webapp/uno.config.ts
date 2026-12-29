import { defineConfig, presetAttributify, presetIcons, presetUno } from 'unocss'

export default defineConfig({
  theme: {
    colors: {
      panel: 'var(--color-panel)',
      surface: 'var(--color-surface)',
      control: 'var(--color-control)',
      'control-hover': 'var(--color-control-hover)',
      line: 'var(--color-line)',
      heading: 'var(--color-heading)',
      foreground: 'var(--color-foreground)',
      muted: 'var(--color-muted)',
      subtle: 'var(--color-subtle)',
      disabled: 'var(--color-disabled)',
      accent: 'var(--color-accent)',
      danger: 'var(--color-danger)',
      success: 'var(--color-success)',
      warning: 'var(--color-warning)',
    },
  },
  shortcuts: [
    {
      logo: 'i-logos-react w-6em h-6em transform transition-800 hover:rotate-180',
    },
    {
      'btn-primary':
        'inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl font-semibold text-white bg-indigo-600 shadow-lg shadow-indigo-950/40 transition-colors duration-200 hover:bg-indigo-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-indigo-400 disabled:pointer-events-none disabled:bg-slate-600 disabled:shadow-none',
      'btn-secondary':
        'inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl border border-line font-semibold text-foreground bg-control transition-colors duration-200 hover:bg-control-hover focus:outline-none focus-visible:ring-2 focus-visible:ring-indigo-400 disabled:pointer-events-none disabled:opacity-40',
      panel:
        'bg-panel backdrop-blur-md border border-line rounded-2xl shadow-2xl',
      'input-control':
        'bg-control border border-line rounded-xl px-4 py-2.5 text-foreground placeholder-subtle transition-colors focus:outline-none focus:border-indigo-400 focus:bg-control-hover',
      'icon-btn':
        'relative inline-grid place-items-center w-11 h-11 lg:w-10 lg:h-10 rounded-xl text-foreground bg-control border border-line transition-colors duration-200 hover:bg-control-hover disabled:opacity-40 disabled:pointer-events-none',
      'control-group':
        'flex items-center gap-0.5 lg:gap-1 rounded-xl bg-control border border-line px-1 lg:px-1.5 py-1',
      'meeting-menu-item':
        'flex min-h-11 w-full items-center gap-3 rounded-xl bg-transparent px-3 py-2 text-left text-sm text-foreground transition-colors hover:bg-control-hover disabled:pointer-events-none disabled:opacity-40',
      chip: 'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-black/50 backdrop-blur text-xs font-medium text-white',
    },
  ],
  variants: [
    matcher => {
      const prefix = 'short-wide:'
      if (!matcher.startsWith(prefix)) return
      return {
        matcher: matcher.slice(prefix.length),
        parent: '@media (min-width: 640px) and (max-height: 700px)',
      }
    },
    matcher => {
      const prefix = 'phone-landscape:'
      if (!matcher.startsWith(prefix)) return
      return {
        matcher: matcher.slice(prefix.length),
        parent: '@media (orientation: landscape) and (max-height: 500px)',
      }
    },
  ],
  presets: [
    presetUno(),
    presetAttributify(),
    presetIcons({
      extraProperties: {
        display: 'inline-block',
        'vertical-align': 'middle',
      },
    }),
  ],
})
