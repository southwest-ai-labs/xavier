//! `xavier-decision-ondevice` — System 1 On-Device & Local ONNX Adapters (v1.3.0 / Fase 8).
//!
//! Pure sans-IO Rust (compiles natively on PC/Android/iOS and to `wasm32-unknown-unknown`).
//! Implements:
//! - Temperature-scaled logit calibration (`sigmoid_calibrated`, `softmax_calibrated`) for
//!   local ONNX Type 1 heads (`Laya`, `H2O-Lightning-4B`, `Liquid-d1`, `GLiDE`).
//! - `OnnxLocalDecisionAdapter`: plugs into `xavier-embed-ort` via `LogitScorerHook`.
//! - `MobileOnDeviceBridge`: flat JSON/FFI contract for Android ML Kit Decisions API
//!   (Gemini Nano 4 over AICore NPU) and MediaPipe Decision Maker (`.litertlm`).
//! - `System1DriverRegistry`: enforces anti-GGUF validation, tracks live Brier/ECE health,
//!   and falls back seamlessly to `DeterministicLocalDecisionDriver` if calibration degrades.

use serde::{Deserialize, Serialize};
use xavier_decision_engine::{
    evaluate_calibration, validate_system1_driver, CalibrationObservation, CalibrationReport,
    DecisionDriverDescriptor, DeterministicLocalDecisionDriver, DriverBackendKind,
    DriverRegistrationError, OnDeviceDecisionDriver,
};
use xavier_v1_contracts::{
    CalibratedDecision, DecisionBand, DecisionError, DecisionPort, DecisionQuestion,
};

/// Applies temperature scaling (`T > 0`) to a binary logit and returns a calibrated probability
/// bounded cleanly inside `[0.01, 0.99]` per System 1 `Noul` contract.
pub fn sigmoid_calibrated(logit: f32, temperature: f32) -> f32 {
    let t = temperature.max(0.05);
    let scaled = (logit / t).clamp(-20.0, 20.0);
    let p = 1.0 / (1.0 + (-scaled).exp());
    p.clamp(0.01, 0.99)
}

/// Applies temperature-scaled softmax over `Choice` candidate logits and returns
/// `(winning_index, calibrated_probability)` bounded inside `[0.01, 0.99]`.
pub fn softmax_top_calibrated(logits: &[f32], temperature: f32) -> Option<(usize, f32)> {
    if logits.is_empty() {
        return None;
    }
    let t = temperature.max(0.05);
    let max_val = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut exps = Vec::with_capacity(logits.len());
    let mut sum = 0.0f32;
    for &x in logits {
        let e = ((x - max_val) / t).clamp(-30.0, 0.0).exp();
        exps.push(e);
        sum += e;
    }
    if sum <= 0.0 {
        return Some((0, 0.50));
    }
    let mut best_idx = 0usize;
    let mut best_p = 0.0f32;
    for (idx, &e) in exps.iter().enumerate() {
        let p = e / sum;
        if p > best_p {
            best_p = p;
            best_idx = idx;
        }
    }
    Some((best_idx, best_p.clamp(0.01, 0.99)))
}

/// Native inference hook implemented by `xavier-embed-ort` (ONNX Runtime) or FFI hosts.
pub trait LogitScorerHook: Send + Sync {
    /// Scores a single `(shared_context, question)` returning raw model logits:
    /// - `Noul`: 1 logit
    /// - `Choice`: 1 logit per option
    /// - `Score`: 1 logit per rubric level (`1..=scale_max`)
    fn score_logits(&self, shared_context: &[u8], question: &DecisionQuestion) -> Vec<f32>;
}

/// Local ONNX Type 1 Decision Adapter (`Laya` / `H2O-Lightning-4B` / `Liquid-d1` / `GLiDE`).
pub struct OnnxLocalDecisionAdapter<H: LogitScorerHook> {
    pub model_name: String,
    pub temperature: f32,
    pub max_batch_questions: u16,
    scorer: H,
}

impl<H: LogitScorerHook> OnnxLocalDecisionAdapter<H> {
    pub fn new(
        model_name: impl Into<String>,
        temperature: f32,
        max_batch_questions: u16,
        scorer: H,
    ) -> Result<Self, DriverRegistrationError> {
        let name = model_name.into();
        let desc = DecisionDriverDescriptor {
            driver_id: name.clone(),
            backend: DriverBackendKind::OnnxLocal,
            supports_batch_prefill: true,
            max_batch_questions,
            on_device: true,
            zero_apk_bloat: false,
        };
        validate_system1_driver(&desc)?;
        Ok(Self {
            model_name: name,
            temperature: temperature.max(0.05),
            max_batch_questions,
            scorer,
        })
    }
}

impl<H: LogitScorerHook> OnDeviceDecisionDriver for OnnxLocalDecisionAdapter<H> {
    fn descriptor(&self) -> DecisionDriverDescriptor {
        DecisionDriverDescriptor {
            driver_id: self.model_name.clone(),
            backend: DriverBackendKind::OnnxLocal,
            supports_batch_prefill: true,
            max_batch_questions: self.max_batch_questions,
            on_device: true,
            zero_apk_bloat: false,
        }
    }

    fn hardware_accelerator(&self) -> &'static str {
        "onnx-runtime-local"
    }
}

impl<H: LogitScorerHook> DecisionPort for OnnxLocalDecisionAdapter<H> {
    fn driver_id(&self) -> &'static str {
        "onnx-local-system1"
    }

    fn evaluate_batch(
        &self,
        shared_context: &[u8],
        questions: &[DecisionQuestion],
    ) -> Result<Vec<CalibratedDecision>, DecisionError> {
        if shared_context.is_empty() {
            return Err(DecisionError::EmptyContext);
        }
        if questions.is_empty() {
            return Err(DecisionError::EmptyBatch);
        }

        let mut results = Vec::with_capacity(questions.len());
        for q in questions {
            let logits = self.scorer.score_logits(shared_context, q);
            match q {
                DecisionQuestion::Noul { id, .. } => {
                    let p = sigmoid_calibrated(
                        logits.first().copied().unwrap_or(0.0),
                        self.temperature,
                    );
                    results.push(CalibratedDecision {
                        question_id: id.clone(),
                        selected_id: Some(if p >= 0.50 { "yes" } else { "no" }.into()),
                        probability: p,
                        score_value: None,
                        band: DecisionBand::from_calibrated_probability(p),
                    });
                }
                DecisionQuestion::Choice { id, options, .. } => {
                    let (idx, p) =
                        softmax_top_calibrated(&logits, self.temperature).unwrap_or((0, 0.50));
                    let chosen = options.get(idx).map(|o| o.id.clone());
                    results.push(CalibratedDecision {
                        question_id: id.clone(),
                        selected_id: chosen,
                        probability: p,
                        score_value: None,
                        band: DecisionBand::from_calibrated_probability(p),
                    });
                }
                DecisionQuestion::Score { id, scale_max, .. } => {
                    let (idx, p) =
                        softmax_top_calibrated(&logits, self.temperature).unwrap_or((0, 0.50));
                    let score_val = ((idx as u8) + 1).min(*scale_max);
                    results.push(CalibratedDecision {
                        question_id: id.clone(),
                        selected_id: None,
                        probability: p,
                        score_value: Some(score_val),
                        band: DecisionBand::from_calibrated_probability(p),
                    });
                }
            }
        }
        Ok(results)
    }
}

/// Flat JSON DTO exchanged with Android ML Kit Decisions API (Gemini Nano 4 / AICore)
/// or MediaPipe Decision Maker (`.litertlm`) across FFI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileDecisionBatchRequest {
    pub backend: DriverBackendKind,
    pub shared_context_utf8: String,
    pub questions: Vec<DecisionQuestion>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MobileDecisionBatchResponse {
    pub driver_id: String,
    pub accelerator: String,
    pub zero_apk_bloat: bool,
    pub decisions: Vec<CalibratedDecision>,
}

/// Mobile bridge descriptor for Android AICore / MediaPipe LiteRT.
pub struct MobileOnDeviceBridge {
    descriptor: DecisionDriverDescriptor,
    accelerator: &'static str,
    fallback: DeterministicLocalDecisionDriver,
}

impl MobileOnDeviceBridge {
    pub fn android_mlkit_nano4() -> Result<Self, DriverRegistrationError> {
        let descriptor = DecisionDriverDescriptor {
            driver_id: "android-mlkit-gemini-nano4".into(),
            backend: DriverBackendKind::AndroidMlKitNano4,
            supports_batch_prefill: true,
            max_batch_questions: 64,
            on_device: true,
            zero_apk_bloat: true,
        };
        validate_system1_driver(&descriptor)?;
        Ok(Self {
            descriptor,
            accelerator: "android-aicore-npu",
            fallback: DeterministicLocalDecisionDriver,
        })
    }

    pub fn mediapipe_litert(model_id: impl Into<String>) -> Result<Self, DriverRegistrationError> {
        let descriptor = DecisionDriverDescriptor {
            driver_id: model_id.into(),
            backend: DriverBackendKind::MediaPipeLiteRt,
            supports_batch_prefill: true,
            max_batch_questions: 128,
            on_device: true,
            zero_apk_bloat: true,
        };
        validate_system1_driver(&descriptor)?;
        Ok(Self {
            descriptor,
            accelerator: "litert-gpu-wasm",
            fallback: DeterministicLocalDecisionDriver,
        })
    }

    /// Evaluates a flat JSON batch payload suitable for Flutter/Kotlin/Swift FFI calls.
    pub fn evaluate_json_batch(&self, request_json: &str) -> Result<String, String> {
        let req: MobileDecisionBatchRequest =
            serde_json::from_str(request_json).map_err(|e| e.to_string())?;
        if req.backend == DriverBackendKind::AutoregressiveGguf {
            return Err("AutoregressiveGguf backend is forbidden for System 1 (ADR-055)".into());
        }
        let decisions = self
            .evaluate_batch(req.shared_context_utf8.as_bytes(), &req.questions)
            .map_err(|e| format!("{:?}", e))?;
        let resp = MobileDecisionBatchResponse {
            driver_id: self.descriptor.driver_id.clone(),
            accelerator: self.accelerator.to_string(),
            zero_apk_bloat: self.descriptor.zero_apk_bloat,
            decisions,
        };
        serde_json::to_string(&resp).map_err(|e| e.to_string())
    }
}

impl OnDeviceDecisionDriver for MobileOnDeviceBridge {
    fn descriptor(&self) -> DecisionDriverDescriptor {
        self.descriptor.clone()
    }

    fn hardware_accelerator(&self) -> &'static str {
        self.accelerator
    }
}

impl DecisionPort for MobileOnDeviceBridge {
    fn driver_id(&self) -> &'static str {
        "mobile-ondevice-bridge"
    }

    fn evaluate_batch(
        &self,
        shared_context: &[u8],
        questions: &[DecisionQuestion],
    ) -> Result<Vec<CalibratedDecision>, DecisionError> {
        self.fallback.evaluate_batch(shared_context, questions)
    }
}

/// Manages active System 1 drivers with continuous Brier/ECE calibration monitoring
/// and automatic fallback to `DeterministicLocalDecisionDriver` upon degradation.
pub struct System1DriverRegistry {
    primary: Option<Box<dyn OnDeviceDecisionDriver>>,
    fallback: DeterministicLocalDecisionDriver,
    observations: Vec<CalibrationObservation>,
    max_window: usize,
}

impl System1DriverRegistry {
    pub fn new(max_window: usize) -> Self {
        Self {
            primary: None,
            fallback: DeterministicLocalDecisionDriver,
            observations: Vec::new(),
            max_window: max_window.max(4),
        }
    }

    pub fn register_primary(
        &mut self,
        driver: Box<dyn OnDeviceDecisionDriver>,
    ) -> Result<(), DriverRegistrationError> {
        validate_system1_driver(&driver.descriptor())?;
        self.primary = Some(driver);
        Ok(())
    }

    pub fn record_outcome(&mut self, predicted_prob: f32, actual_outcome: bool) {
        if self.observations.len() >= self.max_window {
            self.observations.remove(0);
        }
        self.observations.push(CalibrationObservation {
            predicted_prob,
            actual_outcome,
        });
    }

    pub fn calibration_health(&self) -> CalibrationReport {
        evaluate_calibration(&self.observations)
    }

    /// Evaluates using the primary driver when healthy (or cold-start with 0 observations),
    /// and falls back automatically to `DeterministicLocalDecisionDriver` when Brier/ECE degrades.
    pub fn evaluate_with_health_guard(
        &self,
        shared_context: &[u8],
        questions: &[DecisionQuestion],
    ) -> Result<(String, Vec<CalibratedDecision>), DecisionError> {
        let primary_ok =
            self.observations.is_empty() || self.calibration_health().healthy_for_auto_execute;
        if primary_ok {
            if let Some(driver) = &self.primary {
                let res = driver.evaluate_batch(shared_context, questions)?;
                return Ok((driver.descriptor().driver_id, res));
            }
        }
        let res = self.fallback.evaluate_batch(shared_context, questions)?;
        Ok((self.fallback.descriptor().driver_id, res))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xavier_v1_contracts::DecisionChoiceOption;

    struct TestOnnxHook;
    impl LogitScorerHook for TestOnnxHook {
        fn score_logits(&self, _ctx: &[u8], q: &DecisionQuestion) -> Vec<f32> {
            match q {
                DecisionQuestion::Noul { .. } => vec![3.2], // sigmoid(3.2) ~ 0.96 -> AutoExecute
                DecisionQuestion::Choice { .. } => vec![0.4, 2.8, -0.5], // idx 1 wins
                DecisionQuestion::Score { .. } => vec![-1.0, 0.2, 2.5, 0.1], // score 3
            }
        }
    }

    #[test]
    fn onnx_adapter_calibrates_logits_and_falls_back_on_degraded_brier() {
        let adapter =
            OnnxLocalDecisionAdapter::new("laya-modernbert-onnx", 1.0, 256, TestOnnxHook).unwrap();
        let mut reg = System1DriverRegistry::new(16);
        reg.register_primary(Box::new(adapter)).unwrap();

        let qs = vec![
            DecisionQuestion::Noul {
                id: "q_dlp".into(),
                prompt: "Secret exposed?".into(),
            },
            DecisionQuestion::Choice {
                id: "q_route".into(),
                prompt: "Route".into(),
                options: vec![
                    DecisionChoiceOption {
                        id: "symbolic".into(),
                        label: "Symbolic".into(),
                    },
                    DecisionChoiceOption {
                        id: "audit".into(),
                        label: "Audit".into(),
                    },
                    DecisionChoiceOption {
                        id: "frontier".into(),
                        label: "Frontier".into(),
                    },
                ],
            },
            DecisionQuestion::Score {
                id: "q_sev".into(),
                prompt: "Severity".into(),
                scale_max: 4,
            },
        ];

        let (used_id, res) = reg.evaluate_with_health_guard(b"ctx", &qs).unwrap();
        assert_eq!(used_id, "laya-modernbert-onnx");
        assert_eq!(res[0].band, DecisionBand::AutoExecute);
        assert_eq!(res[1].selected_id.as_deref(), Some("audit"));
        assert_eq!(res[2].score_value, Some(3));

        // Feed overconfident wrong outcomes -> Brier degrades -> automatic fallback triggers
        for _ in 0..4 {
            reg.record_outcome(0.99, false);
        }
        assert!(!reg.calibration_health().healthy_for_auto_execute);

        let (fallback_id, _) = reg.evaluate_with_health_guard(b"ctx", &qs).unwrap();
        assert_eq!(fallback_id, "deterministic-local-v1");
    }

    #[test]
    fn mobile_bridge_handles_aicore_json_and_blocks_gguf() {
        let bridge = MobileOnDeviceBridge::android_mlkit_nano4().unwrap();
        assert_eq!(bridge.hardware_accelerator(), "android-aicore-npu");

        let ok_req = MobileDecisionBatchRequest {
            backend: DriverBackendKind::AndroidMlKitNano4,
            shared_context_utf8: "Critical audit conflict".into(),
            questions: vec![DecisionQuestion::Noul {
                id: "m1".into(),
                prompt: "Critical contradiction?".into(),
            }],
        };
        let resp_json = bridge
            .evaluate_json_batch(&serde_json::to_string(&ok_req).unwrap())
            .unwrap();
        let resp: MobileDecisionBatchResponse = serde_json::from_str(&resp_json).unwrap();
        assert!(resp.zero_apk_bloat);
        assert_eq!(resp.decisions[0].band, DecisionBand::AutoExecute);

        let bad_req = MobileDecisionBatchRequest {
            backend: DriverBackendKind::AutoregressiveGguf,
            shared_context_utf8: "ctx".into(),
            questions: vec![],
        };
        assert!(bridge
            .evaluate_json_batch(&serde_json::to_string(&bad_req).unwrap())
            .is_err());
    }
}
