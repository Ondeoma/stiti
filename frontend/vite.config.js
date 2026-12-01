import { defineConfig } from 'vite'
import scalaJS from './vite-scalajs.js'

const backend = process.env.BACKEND ?? 'http://localhost:8124'

export default defineConfig({
  // 画面(Scalactive)は sbt の web プロジェクトから読み込む
  plugins: [scalaJS({ cwd: '..', projectID: 'web' })],
  server: {
    // IPv4 で待ち受ける（LAN には公開しない）
    host: '127.0.0.1',
    port: 5203,
    // コントロール（/api/control）と中継（/relay）の WebSocket も中継する（端末が画面の URL でログインしても使えるように）
    proxy: {
      '/api': { target: backend, ws: true },
      '/auth': backend,
      '/relay': { target: backend, ws: true },
    },
  },
})
