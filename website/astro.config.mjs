import { defineConfig } from "astro/config";
import wgsl from "@vgpu/wgsl/loader-vite";

export default defineConfig({
  devToolbar: { enabled: false },
  vite: { plugins: [wgsl()] },
});
