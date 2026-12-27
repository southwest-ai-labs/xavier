import { Check, Cpu, Zap } from "lucide-react";
import { useTranslation } from "../../i18n";
import type { SystemInfo } from "./OnboardingFlow";

export interface HardwareStepProps {
	systemInfo: SystemInfo;
	useGpu: boolean;
	isScanning?: boolean;
	onChangeUseGpu: (val: boolean) => void;
}

export function HardwareStep({
	systemInfo,
	useGpu,
	isScanning = false,
	onChangeUseGpu,
}: HardwareStepProps) {
	const { t } = useTranslation();

	const cpuDesc =
		systemInfo.total_ram_gb > 0
			? t("onboarding.hardware.cpuDesc", {
					ram: Math.round(systemInfo.total_ram_gb),
				})
			: t("onboarding.hardware.cpuDescUnknownRam");

	return (
		<div className="space-y-4">
			<div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
				{/* GPU Acceleration Card */}
				<button
					type="button"
					data-testid="hardware-card-gpu"
					aria-pressed={useGpu}
					onClick={() => onChangeUseGpu(true)}
					className={`text-left p-5 rounded-xl bg-[var(--surface-card)] transition-all duration-150 flex flex-col justify-between gap-4 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)] ${
						useGpu
							? "border-2 border-emerald-500 shadow-sm"
							: "border border-[var(--border-subtle)] hover:border-[var(--foreground-muted)]/50"
					}`}
				>
					<div className="flex items-start justify-between w-full">
						<div
							className={`w-10 h-10 rounded-xl flex items-center justify-center border ${
								useGpu
									? "bg-emerald-500/15 border-emerald-500/30 text-emerald-500 dark:text-emerald-400"
									: "bg-[var(--surface)] border-[var(--border-subtle)] text-[var(--foreground-muted)]"
							}`}
						>
							<Zap className="w-5 h-5" aria-hidden="true" />
						</div>
						<span
							aria-hidden="true"
							className={`w-5 h-5 rounded-full flex items-center justify-center transition-colors ${
								useGpu
									? "bg-emerald-500 text-emerald-950"
									: "border border-[var(--border-subtle)] bg-[var(--surface)]"
							}`}
						>
							{useGpu && <Check className="w-3.5 h-3.5 stroke-[3]" />}
						</span>
					</div>

					<div>
						<h3 className="text-base font-medium text-[var(--foreground)]">
							{t("onboarding.hardware.gpuTitle")}
						</h3>
						<p className="text-xs sm:text-sm text-[var(--foreground-muted)] mt-1.5 leading-relaxed">
							{systemInfo.has_gpu
								? t("onboarding.hardware.gpuDetected")
								: t("onboarding.hardware.gpuNotDetected")}
						</p>
					</div>
				</button>

				{/* CPU Fallback Card */}
				<button
					type="button"
					data-testid="hardware-card-cpu"
					aria-pressed={!useGpu}
					onClick={() => onChangeUseGpu(false)}
					className={`text-left p-5 rounded-xl bg-[var(--surface-card)] transition-all duration-150 flex flex-col justify-between gap-4 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)] ${
						!useGpu
							? "border-2 border-emerald-500 shadow-sm"
							: "border border-[var(--border-subtle)] hover:border-[var(--foreground-muted)]/50"
					}`}
				>
					<div className="flex items-start justify-between w-full">
						<div
							className={`w-10 h-10 rounded-xl flex items-center justify-center border ${
								!useGpu
									? "bg-emerald-500/15 border-emerald-500/30 text-emerald-500 dark:text-emerald-400"
									: "bg-[var(--surface)] border-[var(--border-subtle)] text-[var(--foreground-muted)]"
							}`}
						>
							<Cpu className="w-5 h-5" aria-hidden="true" />
						</div>
						<span
							aria-hidden="true"
							className={`w-5 h-5 rounded-full flex items-center justify-center transition-colors ${
								!useGpu
									? "bg-emerald-500 text-emerald-950"
									: "border border-[var(--border-subtle)] bg-[var(--surface)]"
							}`}
						>
							{!useGpu && <Check className="w-3.5 h-3.5 stroke-[3]" />}
						</span>
					</div>

					<div>
						<h3 className="text-base font-medium text-[var(--foreground)]">
							{t("onboarding.hardware.cpuTitle")}
						</h3>
						<p className="text-xs sm:text-sm text-[var(--foreground-muted)] mt-1.5 leading-relaxed">
							{cpuDesc}
						</p>
					</div>
				</button>
			</div>

			<div className="flex items-center justify-between gap-2 text-xs text-[var(--foreground-muted)]">
				<p>{t("onboarding.hardware.settingsNote")}</p>
				{isScanning && (
					<span className="font-mono text-[11px] shrink-0">
						{t("onboarding.hardware.checking")}
					</span>
				)}
			</div>
		</div>
	);
}
