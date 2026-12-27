import { ArrowLeft, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "../../i18n";
import { useFeature } from "../../lib/buildFeatures";
import { McpSetupCard } from "../McpSetupCard";
import { HardwareStep } from "./HardwareStep";
import { IntegrationsStep } from "./IntegrationsStep";
import {
	detectInitialSystemInfo,
	fetchSystemHardwareInfo,
	isTauriRuntime,
} from "./systemHardware";

export type SystemInfo = {
	total_ram_gb: number;
	cpu_cores: number;
	has_gpu: boolean;
	openclaw_running: boolean;
	hermes_running: boolean;
};

export type InitialConfig = {
	telegram_token: string;
	use_gpu_model: boolean;
};

export function OnboardingFlow({ onComplete }: { onComplete: () => void }) {
	const { t } = useTranslation();
	const hasTelegram = useFeature("telegram");
	const totalSteps = hasTelegram ? 3 : 2;

	const [step, setStep] = useState(0);
	const [systemInfo, setSystemInfo] = useState<SystemInfo>(() =>
		detectInitialSystemInfo(),
	);
	const [isScanning, setIsScanning] = useState(true);
	const [config, setConfig] = useState<InitialConfig>(() => ({
		telegram_token: "",
		use_gpu_model: detectInitialSystemInfo().has_gpu,
	}));
	const [isSaving, setIsSaving] = useState(false);

	// Track whether the user manually toggled GPU/CPU so background detection
	// never overwrites an explicit user choice.
	const userModifiedGpuRef = useRef(false);

	// Run background hardware detection exactly once on mount (stable deps `[]`
	// so parent re-renders never trigger duplicate /health fetches).
	useEffect(() => {
		let cancelled = false;

		const detect = async () => {
			try {
				const info = await fetchSystemHardwareInfo();
				if (cancelled) return;
				setSystemInfo(info);
				if (!userModifiedGpuRef.current) {
					setConfig((prev) => ({ ...prev, use_gpu_model: info.has_gpu }));
				}
			} catch {
				// Keep synchronous browser defaults if /health or Tauri scan is unavailable.
			} finally {
				if (!cancelled) {
					setIsScanning(false);
				}
			}
		};

		void detect();

		return () => {
			cancelled = true;
		};
	}, []);

	// Clamp activeStep if the optional Telegram step is toggled off.
	const activeStep = Math.min(step, totalSteps - 1);
	const isFinalStep = activeStep === totalSteps - 1;

	const persistAndComplete = async (configToSave: InitialConfig) => {
		try {
			setIsSaving(true);
			if (isTauriRuntime()) {
				const { invoke } = await import("@tauri-apps/api/core");
				await invoke("save_initial_config", { config: configToSave });
			} else {
				localStorage.setItem(
					"xavier_initial_config",
					JSON.stringify({
						telegram_token: configToSave.telegram_token,
						use_gpu_model: configToSave.use_gpu_model,
					}),
				);
			}
			localStorage.setItem("xavier_onboarding_completed", "true");
			onComplete();
		} catch (e) {
			console.error("Error saving config", e);
			if (!isTauriRuntime()) {
				localStorage.setItem("xavier_onboarding_completed", "true");
				onComplete();
			}
		} finally {
			setIsSaving(false);
		}
	};

	const handleSkip = () => {
		void persistAndComplete({
			telegram_token: "",
			use_gpu_model: config.use_gpu_model,
		});
	};

	const handlePrimaryAction = () => {
		if (!isFinalStep) {
			setStep((s) => Math.min(totalSteps - 1, s + 1));
			return;
		}
		void persistAndComplete(config);
	};

	const handleBack = () => {
		setStep((s) => Math.max(0, s - 1));
	};

	const subtitle =
		activeStep === 0
			? t("onboarding.hardware.subtitle")
			: activeStep === 1
				? t("onboarding.mcp.subtitle")
				: t("onboarding.telegram.subtitle");

	const progressPercent = ((activeStep + 1) / totalSteps) * 100;

	return (
		<div
			data-testid="quickstart-modal-backdrop"
			className="fixed inset-0 z-[80] bg-[var(--background)]/75 backdrop-blur-sm flex items-center justify-center p-4 sm:p-6"
		>
			<div
				role="dialog"
				aria-modal="true"
				aria-labelledby="quickstart-modal-title"
				data-testid="quickstart-modal"
				className="relative w-full max-w-2xl bg-[var(--surface)] border border-[var(--border-subtle)] rounded-2xl shadow-2xl overflow-hidden text-[var(--foreground)]"
			>
				{/* Thin Emerald Progress Bar */}
				<div className="w-full h-1 bg-[var(--surface-card)]">
					<div
						className="h-full bg-emerald-500 transition-all duration-300"
						style={{ width: `${progressPercent}%` }}
					/>
				</div>

				{/* Modal Header */}
				<div className="px-6 sm:px-8 pt-6 sm:pt-7 pb-5 flex items-start justify-between gap-4">
					<div>
						<h2
							id="quickstart-modal-title"
							className="text-xl font-semibold tracking-tight text-[var(--foreground)]"
						>
							{t("onboarding.title")}
						</h2>
						<p
							data-testid="quickstart-step-subtitle"
							className="text-xs sm:text-sm text-[var(--foreground-muted)] mt-1"
						>
							{t("onboarding.stepProgress", {
								step: activeStep + 1,
								total: totalSteps,
								subtitle,
							})}
						</p>
					</div>
					<button
						type="button"
						data-testid="quickstart-skip-header-btn"
						disabled={isSaving}
						onClick={handleSkip}
						className="font-mono text-xs text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors py-1 px-2 rounded-lg hover:bg-[var(--surface-hover)] cursor-pointer disabled:opacity-50 shrink-0 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
					>
						{t("onboarding.skipSetup")}
					</button>
				</div>

				{/* Modal Body */}
				<div className="px-6 sm:px-8 pb-6">
					{activeStep === 0 ? (
						<HardwareStep
							systemInfo={systemInfo}
							useGpu={config.use_gpu_model}
							isScanning={isScanning}
							onChangeUseGpu={(val) => {
								userModifiedGpuRef.current = true;
								setConfig((prev) => ({ ...prev, use_gpu_model: val }));
							}}
						/>
					) : activeStep === 1 ? (
						<div data-testid="onboarding-mcp-step">
							<McpSetupCard compact />
						</div>
					) : (
						<IntegrationsStep
							token={config.telegram_token}
							onChangeToken={(val) =>
								setConfig((prev) => ({ ...prev, telegram_token: val }))
							}
						/>
					)}
				</div>

				{/* Modal Footer */}
				<div className="px-6 sm:px-8 py-4 bg-[var(--surface-card)]/60 border-t border-[var(--border-subtle)] flex items-center justify-between gap-3">
					<div className="flex items-center gap-3">
						{activeStep > 0 && (
							<button
								type="button"
								data-testid="quickstart-back-btn"
								disabled={isSaving}
								onClick={handleBack}
								className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-[var(--border-subtle)] text-xs sm:text-sm text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
							>
								<ArrowLeft className="w-3.5 h-3.5" aria-hidden="true" />
								{t("onboarding.back")}
							</button>
						)}
						<button
							type="button"
							data-testid="quickstart-skip-footer-btn"
							disabled={isSaving}
							onClick={handleSkip}
							className="text-xs sm:text-sm text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors cursor-pointer disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
						>
							{t("onboarding.skipForNow")}
						</button>
					</div>

					<button
						type="button"
						data-testid="quickstart-primary-btn"
						disabled={isSaving}
						onClick={handlePrimaryAction}
						className="px-5 py-2.5 rounded-xl bg-emerald-500 hover:bg-emerald-400 text-emerald-950 font-mono text-xs sm:text-sm font-semibold transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed inline-flex items-center gap-2 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
					>
						{isSaving ? (
							<>
								<Loader2 className="w-4 h-4 animate-spin" aria-hidden="true" />
								{t("onboarding.saving")}
							</>
						) : isFinalStep ? (
							t("onboarding.finish")
						) : (
							t("onboarding.continue")
						)}
					</button>
				</div>
			</div>
		</div>
	);
}
