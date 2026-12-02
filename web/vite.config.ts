import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const apiTarget = process.env.LOKIRO_API_TARGET ?? "http://127.0.0.1:7420";
const wsTarget = apiTarget.replace(/^http/i, "ws");

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    port: 5173,
    proxy: {
      "/api": apiTarget,
      "/ws": {
        target: wsTarget,
        ws: true,
      },
      "/mcp": apiTarget,
    },
  },
});
