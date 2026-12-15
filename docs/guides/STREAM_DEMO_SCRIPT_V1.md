# Guion de Stream en Vivo — Xavier `v1.0.0-rc1` (10 Minutos, Cero Humo)

## Regla Editorial del Stream (Honestidad Técnica)
Mostrar **solo código real, pruebas en vivo y métricas medidas**. Distinguir siempre:
- **En vivo hoy:** Xavier local (`:8006` / MCP `:8100`) y CodeGraph.
- **Verificado solo en pruebas aisladas (sin compilación completa ni E2E todavía):** `SplitMultipath` GF(256) (paridad Rust/TS/Python), kits BYO (`Cloudflare` 78 tests / `Neon` / `cPanel`), Training Studio (31 tests Vitest + generador de notebooks). `SealedVectorPack v2` (`xavier-vpack`) aún **no compila** offline: no presentarlo como funcional.
- **En la demo:** el ciphertext del paquete y el corte de Cloudflare son **simulados** (`SIMULATED_*`); la métrica RAG sale del motor de referencia `offline-sim`, no del daemon en vivo. Decirlo en pantalla.
- **Próxima fase:** Consenso multi-validador BFT en `swal-chain`, entidad sin ánimo de lucro `SWAL Network` y transferibilidad abierta de `$SWAL`.

## Escaleta en 4 Actos (10 min)

1. **Min 0:00–2:30 — El Problema y el Ahorro >90% de Tokens (Demo Live):**
   - Muestra un agente de código buscando contexto con `xavier search` / MCP (`PR #4302` + `PR #4303`: `-90.85%` en payload y `CodeGraph` unificado).
   - Ejecuta el dashboard de demostración:
     ```bash
     python3 apps/xavier/scripts/demo/xavier_viral_stream_demo.py --out-html stream_demo_report.html
     ```
2. **Min 2:30–5:00 — Paquetes de Vectores con Doble Cifrado PQ2 y Anti-Rastreo (`SplitMultipath`):**
   - Explica por qué enviar vectores desnudos no protege privacidad y cómo `xavier-vpack` aplica `X25519 + ML-KEM` + cascada `XChaCha20-Poly1305 -> AES-256-GCM` + firma dual `Ed25519 + ML-DSA-65`.
   - Muestra en `stream_demo_report.html` cómo el paquete se divide en 3 fragmentos `GF(256)` con cubetas de `4096 B` y IDs distintos por protocolo (P2P + Cloudflare + Tor v3) y **se reconstruye íntegro aunque Cloudflare devuelva 503**.
3. **Min 5:00–7:30 — Tu Propia Nube Gratis (BYO FSL-1.1) + Google Colab 1-Click:**
   - Enseña la pestaña **Training Studio** en `panel-ui`: corre el **Gate P3**, muestra cómo bloquea un token `ghp_` filtrado y redacta rutas locales antes de salir de tu PC.
   - Haz clic en **1-Click Colab**: explica cómo cualquier persona con **Google AI Pro o Ultra** entrena sus propios embeddings `768d` (`.onnx`) o SLM (`.gguf`) en su propia GPU (T4/L4/A100) respetando al 100% los ToS de Google.
4. **Min 7:30–10:00 — Visión SWAL: Propiedad de los Usuarios sin Especulación Vacía (`ADR-012`):**
   - Explica la identidad por pares (*"existes porque otros te ven"*), Karma Soulbound (La Maloca) separado de la operación comercial (`SWAL Labs` vs `SWAL Network`), y cierra invitando a desarrolladores a levantar su primer nodo Xavier BYO.
