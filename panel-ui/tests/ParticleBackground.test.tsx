import { cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ParticleBackground from "../src/components/ParticleBackground";

type MockCtx = {
  clearRect: ReturnType<typeof vi.fn>;
  beginPath: ReturnType<typeof vi.fn>;
  arc: ReturnType<typeof vi.fn>;
  closePath: ReturnType<typeof vi.fn>;
  fill: ReturnType<typeof vi.fn>;
  moveTo: ReturnType<typeof vi.fn>;
  lineTo: ReturnType<typeof vi.fn>;
  stroke: ReturnType<typeof vi.fn>;
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  strokeStylesSeen: string[];
  lineWidthSets: number[];
};

function createMockCanvasContext(): MockCtx {
  const strokeStylesSeen: string[] = [];
  const lineWidthSets: number[] = [];
  let currentFillStyle = "";
  let currentStrokeStyle = "";
  let currentLineWidth = 0;

  const ctx: MockCtx = {
    clearRect: vi.fn(),
    beginPath: vi.fn(),
    arc: vi.fn(),
    closePath: vi.fn(),
    fill: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    stroke: vi.fn(() => {
      strokeStylesSeen.push(currentStrokeStyle);
    }),
    get fillStyle() {
      return currentFillStyle;
    },
    set fillStyle(val: string) {
      currentFillStyle = val;
    },
    get strokeStyle() {
      return currentStrokeStyle;
    },
    set strokeStyle(val: string) {
      currentStrokeStyle = val;
    },
    get lineWidth() {
      return currentLineWidth;
    },
    set lineWidth(val: number) {
      currentLineWidth = val;
      lineWidthSets.push(val);
    },
    strokeStylesSeen,
    lineWidthSets,
  };

  return ctx;
}

function setViewport(width: number, height: number) {
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    writable: true,
    value: width,
  });
  Object.defineProperty(window, "innerHeight", {
    configurable: true,
    writable: true,
    value: height,
  });
}

function setDocumentHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", {
    configurable: true,
    get: () => hidden,
  });
}

function createMockMatchMedia(initialMatches: boolean) {
  const listeners = new Set<(e: MediaQueryListEvent) => void>();
  let matches = initialMatches;

  const mql = {
    media: "(prefers-reduced-motion: reduce)",
    get matches() {
      return matches;
    },
    onchange: null,
    addEventListener: vi.fn(
      (event: string, listener: (e: MediaQueryListEvent) => void) => {
        if (event === "change") listeners.add(listener);
      },
    ),
    removeEventListener: vi.fn(
      (event: string, listener: (e: MediaQueryListEvent) => void) => {
        if (event === "change") listeners.delete(listener);
      },
    ),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: vi.fn(),
  };

  const matchMediaMock = vi.fn().mockReturnValue(mql);
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: matchMediaMock,
  });

  const triggerChange = (nextMatches: boolean) => {
    matches = nextMatches;
    const event = { matches: nextMatches } as MediaQueryListEvent;
    for (const listener of listeners) {
      listener(event);
    }
  };

  return { mql, matchMediaMock, triggerChange, listeners };
}

function createDeterministicRng(seed = 42) {
  let state = seed >>> 0;
  return () => {
    state = (1664525 * state + 1013904223) >>> 0;
    return state / 0x100000000;
  };
}

describe("ParticleBackground", () => {
  const originalMatchMedia = window.matchMedia;
  const originalRaf = window.requestAnimationFrame;
  const originalCancelRaf = window.cancelAnimationFrame;
  const originalGetContext = HTMLCanvasElement.prototype.getContext;
  const originalHiddenDescriptor = Object.getOwnPropertyDescriptor(
    Document.prototype,
    "hidden",
  );

  let mockCtx: MockCtx;
  let rafCallbacks: Map<number, FrameRequestCallback>;
  let nextRafId: number;
  let rafSpy: ReturnType<typeof vi.fn>;
  let cancelRafSpy: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    mockCtx = createMockCanvasContext();
    rafCallbacks = new Map();
    nextRafId = 1;

    HTMLCanvasElement.prototype.getContext = vi
      .fn()
      .mockReturnValue(mockCtx) as unknown as typeof HTMLCanvasElement.prototype.getContext;

    rafSpy = vi.fn((cb: FrameRequestCallback) => {
      const id = nextRafId++;
      rafCallbacks.set(id, cb);
      return id;
    });
    cancelRafSpy = vi.fn((id: number) => {
      rafCallbacks.delete(id);
    });

    window.requestAnimationFrame = rafSpy;
    window.cancelAnimationFrame = cancelRafSpy;
    setDocumentHidden(false);
    setViewport(1920, 1080);
    createMockMatchMedia(false);
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    window.matchMedia = originalMatchMedia;
    window.requestAnimationFrame = originalRaf;
    window.cancelAnimationFrame = originalCancelRaf;
    HTMLCanvasElement.prototype.getContext = originalGetContext;
    if (originalHiddenDescriptor) {
      Object.defineProperty(document, "hidden", originalHiddenDescriptor);
    } else {
      setDocumentHidden(false);
    }
  });

  const runNextFrame = () => {
    const entries = Array.from(rafCallbacks.entries());
    rafCallbacks.clear();
    for (const [, cb] of entries) {
      cb(performance.now());
    }
  };

  it("caps particle count at 140 on 3840x2160 viewports and scales below cap on small viewports", () => {
    setViewport(3840, 2160);
    const { unmount } = render(<ParticleBackground />);

    // First frame renders immediately on mount: 140 arcs, not 1036
    expect(mockCtx.arc).toHaveBeenCalledTimes(140);
    expect(mockCtx.fill).toHaveBeenCalledTimes(1);
    unmount();

    mockCtx.arc.mockClear();
    mockCtx.fill.mockClear();

    setViewport(400, 400);
    render(<ParticleBackground />);
    // Math.floor((400 * 400) / 8000) === 20
    expect(mockCtx.arc).toHaveBeenCalledTimes(20);
    expect(mockCtx.fill).toHaveBeenCalledTimes(1);
  });

  it("batches particle fills into 1 call and edge strokes into at most 5 opacity buckets per frame", () => {
    // Tight viewport guarantees dense connections across all opacity buckets
    setViewport(400, 400);
    vi.spyOn(Math, "random").mockImplementation(createDeterministicRng(1337));

    render(<ParticleBackground />);

    expect(mockCtx.fill).toHaveBeenCalledTimes(1);
    expect(mockCtx.stroke.mock.calls.length).toBeGreaterThan(0);
    expect(mockCtx.stroke.mock.calls.length).toBeLessThanOrEqual(5);
    expect(mockCtx.lineWidthSets).toEqual([0.5]);

    const allowedStyles = new Set([
      "rgba(255, 255, 255, 0.045)",
      "rgba(255, 255, 255, 0.035)",
      "rgba(255, 255, 255, 0.025)",
      "rgba(255, 255, 255, 0.015)",
      "rgba(255, 255, 255, 0.005)",
    ]);
    for (const style of mockCtx.strokeStylesSeen) {
      expect(allowedStyles.has(style)).toBe(true);
    }
  });

  it("guards against distance === 0 in Particle.update so coordinates never become NaN", () => {
    setViewport(200, 200);
    // All particles spawn at (100, 100), matching initial mouse (innerWidth/2, innerHeight/2)
    vi.spyOn(Math, "random").mockReturnValue(0.5);

    render(<ParticleBackground />);
    runNextFrame();

    expect(mockCtx.arc).toHaveBeenCalled();
    for (const call of mockCtx.arc.mock.calls) {
      const [x, y, size] = call as [number, number, number];
      expect(Number.isFinite(x)).toBe(true);
      expect(Number.isFinite(y)).toBe(true);
      expect(Number.isFinite(size)).toBe(true);
    }
  });

  it("pauses animation on visibilitychange when hidden and resumes cleanly when visible", () => {
    render(<ParticleBackground />);

    expect(rafSpy).toHaveBeenCalledTimes(1);
    expect(rafCallbacks.size).toBe(1);
    const firstFrameId = rafSpy.mock.results[0].value as number;

    // Hide tab
    setDocumentHidden(true);
    document.dispatchEvent(new Event("visibilitychange"));

    expect(cancelRafSpy).toHaveBeenCalledWith(firstFrameId);
    expect(rafCallbacks.size).toBe(0);

    const fillsBeforeVisible = mockCtx.fill.mock.calls.length;
    runNextFrame();
    expect(mockCtx.fill).toHaveBeenCalledTimes(fillsBeforeVisible);

    // Show tab again
    setDocumentHidden(false);
    document.dispatchEvent(new Event("visibilitychange"));

    expect(mockCtx.fill).toHaveBeenCalledTimes(fillsBeforeVisible + 1);
    expect(rafCallbacks.size).toBe(1);
  });

  it("cancels pending frame before starting a new one on resize to prevent duplicate loops", () => {
    render(<ParticleBackground />);
    expect(rafCallbacks.size).toBe(1);
    const initialId = rafSpy.mock.results[0].value as number;

    setViewport(1280, 720);
    window.dispatchEvent(new Event("resize"));

    expect(cancelRafSpy).toHaveBeenCalledWith(initialId);
    expect(rafCallbacks.size).toBe(1);
  });

  it("draws a single static frame without requestAnimationFrame when prefers-reduced-motion is active", () => {
    const { triggerChange } = createMockMatchMedia(true);

    render(<ParticleBackground />);

    expect(mockCtx.fill).toHaveBeenCalledTimes(1);
    expect(rafSpy).not.toHaveBeenCalled();

    // Toggling reduced motion off should resume animation
    triggerChange(false);
    expect(rafSpy).toHaveBeenCalledTimes(1);
    expect(rafCallbacks.size).toBe(1);

    // Toggling reduced motion back on should cancel RAF and draw a static frame
    const activeId = rafSpy.mock.results[0].value as number;
    triggerChange(true);
    expect(cancelRafSpy).toHaveBeenCalledWith(activeId);
    expect(rafCallbacks.size).toBe(0);
  });

  it("defaults to normal motion when window.matchMedia is undefined", () => {
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      writable: true,
      value: undefined,
    });

    expect(() => render(<ParticleBackground />)).not.toThrow();
    expect(mockCtx.fill).toHaveBeenCalledTimes(1);
    expect(rafSpy).toHaveBeenCalledTimes(1);
  });

  it("removes all listeners and cancels pending frame on unmount", () => {
    const { mql } = createMockMatchMedia(false);
    const removeWindowListenerSpy = vi.spyOn(window, "removeEventListener");
    const removeDocListenerSpy = vi.spyOn(document, "removeEventListener");

    const { unmount } = render(<ParticleBackground />);
    const pendingId = rafSpy.mock.results[0].value as number;

    unmount();

    expect(cancelRafSpy).toHaveBeenCalledWith(pendingId);
    expect(removeWindowListenerSpy).toHaveBeenCalledWith(
      "resize",
      expect.any(Function),
    );
    expect(removeWindowListenerSpy).toHaveBeenCalledWith(
      "mousemove",
      expect.any(Function),
    );
    expect(removeDocListenerSpy).toHaveBeenCalledWith(
      "visibilitychange",
      expect.any(Function),
    );
    expect(mql.removeEventListener).toHaveBeenCalledWith(
      "change",
      expect.any(Function),
    );
  });

  it("benchmarks optimized per-frame cost and stroke count against baseline at 1920x1080 and 3840x2160", () => {
    const measureBaseline = (width: number, height: number, frames: number) => {
      const rand = createDeterministicRng(2026);
      let strokes = 0;
      const mouse = { x: width / 2, y: height / 2, radius: 120 };
      const count = Math.floor((width * height) / 8000);
      const particles = Array.from({ length: count }, () => {
        const x = rand() * width;
        const y = rand() * height;
        return { x, y, baseX: x, baseY: y, density: rand() * 30 + 1 };
      });

      const noop = () => {};
      const ctx = {
        clearRect: noop,
        beginPath: noop,
        arc: noop,
        closePath: noop,
        fill: noop,
        moveTo: noop,
        lineTo: noop,
        stroke: () => {
          strokes++;
        },
        fillStyle: "",
        strokeStyle: "",
        lineWidth: 0,
      };

      const t0 = performance.now();
      for (let f = 0; f < frames; f++) {
        ctx.clearRect();
        for (let i = 0; i < particles.length; i++) {
          const p = particles[i];
          const dx = mouse.x - p.x;
          const dy = mouse.y - p.y;
          const dist = Math.sqrt(dx * dx + dy * dy);
          if (dist < mouse.radius && dist > 0) {
            const fx = dx / dist;
            const fy = dy / dist;
            const force = (mouse.radius - dist) / mouse.radius;
            p.x += fx * force * p.density * -0.6 - fy * force * p.density * 1.5;
            p.y += fy * force * p.density * -0.6 + fx * force * p.density * 1.5;
          } else {
            if (p.x !== p.baseX) p.x -= (p.x - p.baseX) / 20;
            if (p.y !== p.baseY) p.y -= (p.y - p.baseY) / 20;
          }
          p.baseX += (rand() - 0.5) * 0.5;
          p.baseY += (rand() - 0.5) * 0.5;
          ctx.fillStyle = "rgba(255, 255, 255, 0.1)";
          ctx.beginPath();
          ctx.arc();
          ctx.closePath();
          ctx.fill();

          for (let j = i; j < particles.length; j++) {
            const edx = p.x - particles[j].x;
            const edy = p.y - particles[j].y;
            const edist = Math.sqrt(edx * edx + edy * edy);
            if (edist < 100) {
              ctx.beginPath();
              ctx.strokeStyle = `rgba(255, 255, 255, ${0.05 - edist / 2000})`;
              ctx.lineWidth = 0.5;
              ctx.moveTo();
              ctx.lineTo();
              ctx.stroke();
            }
          }
        }
      }

      return {
        avgMs: (performance.now() - t0) / frames,
        strokesPerFrame: strokes / frames,
      };
    };

    const measureOptimized = (
      width: number,
      height: number,
      frames: number,
    ) => {
      let strokes = 0;
      let fills = 0;
      const noop = () => {};
      const fastCtx = {
        clearRect: noop,
        beginPath: noop,
        arc: noop,
        closePath: noop,
        fill: () => {
          fills++;
        },
        moveTo: noop,
        lineTo: noop,
        stroke: () => {
          strokes++;
        },
        fillStyle: "",
        strokeStyle: "",
        lineWidth: 0,
      };
      HTMLCanvasElement.prototype.getContext = vi
        .fn()
        .mockReturnValue(fastCtx) as unknown as typeof HTMLCanvasElement.prototype.getContext;

      const rng = createDeterministicRng(2026);
      vi.spyOn(Math, "random").mockImplementation(rng);
      setViewport(width, height);

      const { unmount } = render(<ParticleBackground />);
      // Reset counters after initial mount frame
      strokes = 0;
      fills = 0;

      const t0 = performance.now();
      for (let f = 0; f < frames; f++) {
        runNextFrame();
      }
      const avgMs = (performance.now() - t0) / frames;
      unmount();

      return {
        avgMs,
        strokesPerFrame: strokes / frames,
        fillsPerFrame: fills / frames,
      };
    };

    const frames = 20;
    const baseline1080 = measureBaseline(1920, 1080, frames);
    const optimized1080 = measureOptimized(1920, 1080, frames);

    const baseline4k = measureBaseline(3840, 2160, frames);
    const optimized4k = measureOptimized(3840, 2160, frames);

    // Log benchmark summary for verification output
    console.info(
      `[ParticleBackground benchmark] 1920x1080: baseline=${baseline1080.avgMs.toFixed(3)}ms (${baseline1080.strokesPerFrame.toFixed(1)} strokes/f) -> optimized=${optimized1080.avgMs.toFixed(3)}ms (${optimized1080.strokesPerFrame.toFixed(1)} strokes/f)`,
    );
    console.info(
      `[ParticleBackground benchmark] 3840x2160: baseline=${baseline4k.avgMs.toFixed(3)}ms (${baseline4k.strokesPerFrame.toFixed(1)} strokes/f) -> optimized=${optimized4k.avgMs.toFixed(3)}ms (${optimized4k.strokesPerFrame.toFixed(1)} strokes/f)`,
    );

    expect(optimized1080.fillsPerFrame).toBe(1);
    expect(optimized1080.strokesPerFrame).toBeLessThanOrEqual(5);
    expect(optimized1080.strokesPerFrame).toBeLessThan(
      baseline1080.strokesPerFrame,
    );

    expect(optimized4k.fillsPerFrame).toBe(1);
    expect(optimized4k.strokesPerFrame).toBeLessThanOrEqual(5);
    expect(optimized4k.strokesPerFrame).toBeLessThan(
      baseline4k.strokesPerFrame,
    );
    expect(optimized4k.avgMs).toBeLessThan(baseline4k.avgMs);
  });
});
