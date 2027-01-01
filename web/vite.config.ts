import { resolve } from 'node:path'
import { defineConfig } from 'vite'

export default defineConfig(({ command }) => ({
  define: { __BYTE_PREVIEW__: command === 'serve' },
  build: {
    rollupOptions: {
      input: {
        auth: resolve('auth/index.html'),
        miniapp: resolve('miniapp/index.html'),
      },
      output: {
        entryFileNames: 'assets/[name].js',
        chunkFileNames: 'assets/ui.js',
        assetFileNames: 'assets/ui[extname]',
      },
    },
  },
}))
