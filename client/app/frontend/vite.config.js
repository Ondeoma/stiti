import { defineConfig } from "vite";
import scalaJSPlugin from "@scala-js/vite-plugin-scalajs";

export default defineConfig({
  // Tauri から相対パスで読み込む
  base: "./",
  plugins: [scalaJSPlugin({ cwd: ".", projectID: "frontend" })],
  // 開発用のポート（design.md の「画面（Vite）」とは別. 端末の画面は 5204）
  server: { port: 5204, strictPort: true },
  // Scala.js の出力は 1 つのモジュールで、分けられない. sbt のコンパイルの時間の警告も出さない
  build: { chunkSizeWarningLimit: 1500, rolldownOptions: { checks: { pluginTimings: false } } },
  clearScreen: false,
});
