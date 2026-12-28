import { readFileSync } from 'node:fs'
import { defineConfig } from 'vite'

const license = readFileSync(new URL('./node_modules/lightweight-charts/LICENSE', import.meta.url), 'utf8')

export default defineConfig({
  esbuild: { legalComments: 'eof' },
  build: {
    rollupOptions: {
      output: {
        entryFileNames: 'assets/app.js',
        assetFileNames: 'assets/app[extname]',
        banner: `/*! TradingView Lightweight Charts™\n${license}\n*/`,
      },
    },
  },
})
