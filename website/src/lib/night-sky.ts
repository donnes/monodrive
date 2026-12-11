/// <reference types="@webgpu/types" />
/// <reference types="@vgpu/wgsl/wgsl-types" />
import { effect, frame, init, surface } from "vgpu";
import shader from "./night-sky.wgsl";

const ARRIVAL_MS = 1900;

/**
 * Draws `night`'s sky with WebGPU from the next time `nightly` is picked,
 * playing its arrival each time and drawing nothing once it settles. On any
 * GPU error or device loss, the CSS sky takes back over.
 */
export async function nightSky(night: HTMLElement, nightly: HTMLInputElement) {
  const gpu = await init();
  const canvas = document.createElement("canvas");
  night.append(canvas);
  const target = surface(gpu, canvas, { dpr: [1, 2], alphaMode: "premultiplied", clearColor: [0, 0, 0, 0] });
  const sky = await effect(gpu, shader).compile(target);
  const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");
  const detach = new AbortController();
  let progress = 1;
  let start = 0;
  let raf = 0;

  const draw = () => {
    sky.set({ sky: { size: [canvas.clientWidth, canvas.clientHeight], progress } });
    frame(gpu, (f) => f.pass(target, sky));
  };
  const tick = (now: number) => {
    progress = Math.min(1, (now - start) / ARRIVAL_MS);
    draw();
    raf = progress < 1 && nightly.checked ? requestAnimationFrame(tick) : 0;
  };
  const arrive = () => {
    cancelAnimationFrame(raf);
    night.setAttribute("data-gpu", "");
    const still = reducedMotion.matches;
    start = performance.now();
    progress = still ? 1 : 0;
    draw();
    raf = still ? 0 : requestAnimationFrame(tick);
  };
  const resized = new ResizeObserver(() => night.hasAttribute("data-gpu") && nightly.checked && !raf && draw());
  const fallBack = () => {
    detach.abort();
    resized.disconnect();
    cancelAnimationFrame(raf);
    night.removeAttribute("data-gpu");
    canvas.remove();
  };

  nightly.addEventListener("change", arrive, { signal: detach.signal });
  resized.observe(canvas);
  gpu.onError(fallBack);
  gpu.lost.then(fallBack);
}
