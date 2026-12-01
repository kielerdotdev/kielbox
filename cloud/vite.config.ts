import { defineConfig } from 'vite'
import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { cloudflare } from '@cloudflare/vite-plugin'

const statePath = process.env.KIELBOX_CLOUD_STATE

export default defineConfig({
  resolve: { tsconfigPaths: true },
  plugins: [
    cloudflare({
      viteEnvironment: { name: 'ssr' },
      persistState: statePath ? { path: statePath } : true,
    }),
    tailwindcss(),
    tanstackStart(),
    viteReact(),
  ],
})
