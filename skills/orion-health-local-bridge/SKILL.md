---
name: orion-health-local-bridge
description: Puente operativo local-first para asistir al usuario con comidas, gasto energético (BioHuman), canasta verificada GOS y datos clínicos de OrionHealth cumpliendo swal.health/v1 y ADR-ORION-002 (cero PHI en nube).
---

# OrionHealth ↔ BioHuman ↔ GOS — Puente Agéntico Local-First

Usa este skill cuando el usuario pida registrar, revisar o planificar sus comidas, balance energético, proteína diaria o resúmenes de salud usando el ecosistema SWAL (`OrionHealth`, `BioHuman`, `GOS`) desde Xavier en modo **100 % local-first**.

## Reglas inviolables (ADR-ORION-002 + `swal.health/v1`)

1. **Cero PHI fuera de `localhost`:** nunca envíes diagnósticos, códigos CIE-10, medicación, signos vitales, notas clínicas ni resultados de laboratorio a APIs en la nube, logs o memorias compartidas.
2. **Solo `dietary-profile` cero PHI hacia afuera:** cuando interactúes con planificadores gastronómicos externos (GOS / Fize), comparte únicamente `kcalTargetPerDay`, `proteinTargetGPerDay`, `allergens` y la bandera booleana `requiresClinicalSupervision` (nunca el diagnóstico subyacente).
3. **Capa 1 (L0) determinista primero:** todos los cálculos de TDEE, balance calórico, proteína en `g/kg/día`, distribución por comida y alertas clínicas se ejecutan en `apps/OrionHealth/src-astro/src/lib/agent/nutritionEnergyEngine.ts` y `agentBriefBuilder.ts`. Nunca inventes macros ni metas.
4. **Bandera roja cortocircuita todo:** si `redFlagShortCircuit === true`, pausa cualquier recomendación nutricional o síntesis generativa y entrega únicamente la alerta de triaje urgente.
5. **Cautela clínica (`CLINICAL_PROTEIN_CAUTION`):** ante antecedentes renales (`N18`/`N19`), hepáticos (`K70`/`K72`/`K74`) o trastornos de la conducta alimentaria (`F50`), no emitas metas hiperproteicas automáticas; entrega preguntas concretas para el médico tratante.
6. **`CitationGate` fail-closed:** toda redacción generativa de Capa 2 (`aiOptIn: true`, únicamente sobre interfaz loopback `127.0.0.1` / `localhost` / WebGPU local) debe pasar `verifyCitations(generated, brief.corpusSnippets)`. Si falla, degrada a las tarjetas deterministas `brief.cards`.

## Flujo operativo paso a paso

1. **Intercambio de datos (`swal.health/v1`):**
   - Importa sesiones de entrenamiento (`workout-session`) y peso (`bodyweight-log`, LOINC `29463-7`) de `BioHuman`, o comidas (`meal-log`) vía `ecosystemExchange.ts` (`importSwalHealthFile`).
   - Exporta solo perfil dietario consentido con `exportDietaryProfileFile` (cero PHI).
2. **Cálculo de macros con fuentes verificadas GOS:**
   - Usa `computeMealFromGosBasket()` (`gosBaseBasket.ts`) para calcular porciones offline con los 28 básicos verificados USDA FoodData Central (`FDC ID` + URL oficial).
   - Si un ingrediente no está en la canasta verificada, repórtalo en `unmatchedQueries` y nunca inventes sus macros.
3. **Evaluación diaria y generación de brief:**
   - Ejecuta `evaluateDailyNutritionEnergy()` → `buildDailyAgentBrief()`.
   - Por defecto entrega el resultado determinista L0 (`brief.cards`, `brief.mealSuggestions`, `brief.doctorQuestions`).
   - Solo si el usuario activó `aiOptIn: true` con un modelo local en loopback (p. ej. Ollama/Gemma en `127.0.0.1:11434`), ejecuta `runSafeCapa2Synthesis()`.

## Verificación rápida (sin tocar producción)

```bash
cd "$SWAL_ROOT/apps/OrionHealth/src-astro"
pnpm run check
pnpm vitest run src/lib/agent/ src/lib/app/real/ecosystemExchange.test.ts
```
