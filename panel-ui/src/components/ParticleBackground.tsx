import { memo, useEffect, useRef } from "react";

const MAX_PARTICLES = 140;
const CONNECTION_DISTANCE = 100;
const CONNECTION_DISTANCE_SQ = CONNECTION_DISTANCE * CONNECTION_DISTANCE;
const CELL_SIZE = CONNECTION_DISTANCE;
const CELL_KEY_OFFSET = 32768;
const CELL_KEY_STRIDE = 65536;
const PARTICLE_FILL_STYLE = "rgba(255, 255, 255, 0.1)";
const EDGE_LINE_WIDTH = 0.5;
const EDGE_STROKE_STYLES = [
  "rgba(255, 255, 255, 0.045)",
  "rgba(255, 255, 255, 0.035)",
  "rgba(255, 255, 255, 0.025)",
  "rgba(255, 255, 255, 0.015)",
  "rgba(255, 255, 255, 0.005)",
] as const;

const getCellKey = (cellX: number, cellY: number) =>
  (cellX + CELL_KEY_OFFSET) * CELL_KEY_STRIDE + (cellY + CELL_KEY_OFFSET);

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Wrapped ParticleBackground in React.memo(), capped particle count,
 *         partitioned neighbor lookups in a 100px spatial grid, batched canvas
 *         fills/strokes, and added visibility and reduced-motion lifecycle guards.
 * 🎯 Why: Uncapped viewport scaling and O(N^2) per-edge strokes created unbounded
 *         per-frame CPU/GPU work and kept running in hidden tabs or reduced motion.
 * 📊 Impact: Bounds particle count (<= 140), batches fills to 1 call/frame and
 *         strokes to <= 5 bucketed calls/frame, and pauses work when inactive.
 */
const ParticleBackground = memo(function ParticleBackground() {
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let particles: Particle[] = [];
    let animationFrameId: number | null = null;
    const spatialGrid = new Map<number, number[]>();
    const edgeBuckets: number[][] = EDGE_STROKE_STYLES.map(() => []);

    const mouse = {
      x: window.innerWidth / 2,
      y: window.innerHeight / 2,
      radius: 120,
    };
    const mouseRadiusSq = mouse.radius * mouse.radius;

    const mediaQuery =
      typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-reduced-motion: reduce)")
        : null;
    let prefersReducedMotion = mediaQuery?.matches ?? false;

    const stopAnimation = () => {
      if (animationFrameId !== null) {
        cancelAnimationFrame(animationFrameId);
        animationFrameId = null;
      }
    };

    class Particle {
      x: number;
      y: number;
      size: number;
      baseX: number;
      baseY: number;
      density: number;

      constructor(x: number, y: number, size: number) {
        this.x = x;
        this.y = y;
        this.size = size;
        this.baseX = x;
        this.baseY = y;
        this.density = Math.random() * 30 + 1;
      }

      update() {
        const dx = mouse.x - this.x;
        const dy = mouse.y - this.y;
        const distSq = dx * dx + dy * dy;

        // Interaction: repel or swirl
        if (distSq < mouseRadiusSq) {
          if (distSq > 0) {
            const distance = Math.sqrt(distSq);
            const forceDirectionX = dx / distance;
            const forceDirectionY = dy / distance;
            const maxDistance = mouse.radius;
            const force = (maxDistance - distance) / maxDistance;

            // Add a bit of swirling
            const directionX =
              forceDirectionX * force * this.density * -0.6 -
              forceDirectionY * force * this.density * 1.5;
            const directionY =
              forceDirectionY * force * this.density * -0.6 +
              forceDirectionX * force * this.density * 1.5;

            this.x += directionX;
            this.y += directionY;
          }
        } else {
          // Return to base position
          if (this.x !== this.baseX) {
            const baseDx = this.x - this.baseX;
            this.x -= baseDx / 20;
          }
          if (this.y !== this.baseY) {
            const baseDy = this.y - this.baseY;
            this.y -= baseDy / 20;
          }
        }

        // Gentle drift
        this.baseX += (Math.random() - 0.5) * 0.5;
        this.baseY += (Math.random() - 0.5) * 0.5;
      }
    }

    const initParticles = () => {
      particles = [];
      const numberOfParticles = Math.min(
        MAX_PARTICLES,
        Math.floor((canvas.width * canvas.height) / 8000),
      );
      for (let i = 0; i < numberOfParticles; i++) {
        const size = Math.random() * 2 + 1;
        const x = Math.random() * canvas.width;
        const y = Math.random() * canvas.height;
        particles.push(new Particle(x, y, size));
      }
    };

    const renderFrame = (shouldUpdate: boolean) => {
      ctx.clearRect(0, 0, canvas.width, canvas.height);

      if (particles.length === 0) return;

      spatialGrid.clear();
      for (let b = 0; b < edgeBuckets.length; b++) {
        edgeBuckets[b].length = 0;
      }

      // Batch all particle fills into one path and populate the spatial grid
      ctx.fillStyle = PARTICLE_FILL_STYLE;
      ctx.beginPath();
      for (let i = 0; i < particles.length; i++) {
        const particle = particles[i];
        if (shouldUpdate) {
          particle.update();
        }

        ctx.moveTo(particle.x + particle.size, particle.y);
        ctx.arc(particle.x, particle.y, particle.size, 0, Math.PI * 2);

        const cellX = Math.floor(particle.x / CELL_SIZE);
        const cellY = Math.floor(particle.y / CELL_SIZE);
        const key = getCellKey(cellX, cellY);
        const cell = spatialGrid.get(key);
        if (cell) {
          cell.push(i);
        } else {
          spatialGrid.set(key, [i]);
        }
      }
      ctx.fill();

      // Find nearby pairs via 3x3 neighbor cells and bucket edges by opacity
      const bucketCount = EDGE_STROKE_STYLES.length;
      for (let i = 0; i < particles.length; i++) {
        const particleA = particles[i];
        const cellX = Math.floor(particleA.x / CELL_SIZE);
        const cellY = Math.floor(particleA.y / CELL_SIZE);

        for (let ox = -1; ox <= 1; ox++) {
          for (let oy = -1; oy <= 1; oy++) {
            const neighbors = spatialGrid.get(
              getCellKey(cellX + ox, cellY + oy),
            );
            if (!neighbors) continue;

            for (let n = 0; n < neighbors.length; n++) {
              const j = neighbors[n];
              if (j <= i) continue;

              const particleB = particles[j];
              const dx = particleA.x - particleB.x;
              const dy = particleA.y - particleB.y;
              const distSq = dx * dx + dy * dy;

              if (distSq < CONNECTION_DISTANCE_SQ) {
                const distance = Math.sqrt(distSq);
                const bucketIndex = Math.min(
                  bucketCount - 1,
                  Math.floor((distance / CONNECTION_DISTANCE) * bucketCount),
                );
                edgeBuckets[bucketIndex].push(
                  particleA.x,
                  particleA.y,
                  particleB.x,
                  particleB.y,
                );
              }
            }
          }
        }
      }

      // Issue one stroke call per non-empty opacity bucket
      ctx.lineWidth = EDGE_LINE_WIDTH;
      for (let b = 0; b < bucketCount; b++) {
        const bucket = edgeBuckets[b];
        if (bucket.length === 0) continue;

        ctx.beginPath();
        ctx.strokeStyle = EDGE_STROKE_STYLES[b];
        for (let k = 0; k < bucket.length; k += 4) {
          ctx.moveTo(bucket[k], bucket[k + 1]);
          ctx.lineTo(bucket[k + 2], bucket[k + 3]);
        }
        ctx.stroke();
      }
    };

    const animate = () => {
      animationFrameId = null;
      if (document.hidden || prefersReducedMotion) return;

      renderFrame(true);
      animationFrameId = requestAnimationFrame(animate);
    };

    const startAnimation = () => {
      stopAnimation();
      if (document.hidden || prefersReducedMotion) return;
      animate();
    };

    const handleResize = () => {
      canvas.width = window.innerWidth;
      canvas.height = window.innerHeight;
      initParticles();

      if (prefersReducedMotion) {
        stopAnimation();
        if (!document.hidden) {
          renderFrame(false);
        }
      } else if (!document.hidden) {
        startAnimation();
      }
    };

    const handleMouseMove = (e: MouseEvent) => {
      mouse.x = e.x;
      mouse.y = e.y;
    };

    const handleVisibilityChange = () => {
      if (document.hidden) {
        stopAnimation();
      } else if (prefersReducedMotion) {
        renderFrame(false);
      } else {
        startAnimation();
      }
    };

    const handleReducedMotionChange = (e: MediaQueryListEvent) => {
      prefersReducedMotion = e.matches;
      if (prefersReducedMotion) {
        stopAnimation();
        if (!document.hidden) {
          renderFrame(false);
        }
      } else if (!document.hidden) {
        startAnimation();
      }
    };

    window.addEventListener("resize", handleResize);
    window.addEventListener("mousemove", handleMouseMove);
    document.addEventListener("visibilitychange", handleVisibilityChange);
    if (mediaQuery) {
      if (typeof mediaQuery.addEventListener === "function") {
        mediaQuery.addEventListener("change", handleReducedMotionChange);
      } else if (typeof mediaQuery.addListener === "function") {
        mediaQuery.addListener(handleReducedMotionChange);
      }
    }

    handleResize();

    return () => {
      window.removeEventListener("resize", handleResize);
      window.removeEventListener("mousemove", handleMouseMove);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      if (mediaQuery) {
        if (typeof mediaQuery.removeEventListener === "function") {
          mediaQuery.removeEventListener("change", handleReducedMotionChange);
        } else if (typeof mediaQuery.removeListener === "function") {
          mediaQuery.removeListener(handleReducedMotionChange);
        }
      }
      stopAnimation();
    };
  }, []);

  return (
    <canvas
      ref={canvasRef}
      className="absolute top-0 left-0 w-full h-full z-0 pointer-events-none"
    />
  );
});

export default ParticleBackground;
