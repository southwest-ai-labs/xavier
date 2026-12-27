import { ShieldCheck, X } from "lucide-react";
import React from "react";
import { useTranslation } from "../../i18n";

export interface SecurityReminderBannerProps {
	health: string;
	onSetup2FA: () => void;
	onDismiss: () => void;
}

function getStatusBadge(health: string, t: (key: string) => string) {
	const normalized = health.toLowerCase();
	if (normalized === "ok" || normalized === "online" || normalized === "healthy") {
		return {
			label: t("onboarding.securityBanner.statusOnline"),
			dotClass: "bg-emerald-500",
			textClass: "text-emerald-600 dark:text-emerald-400",
		};
	}
	if (normalized === "degraded") {
		return {
			label: t("onboarding.securityBanner.statusDegraded"),
			dotClass: "bg-amber-500",
			textClass: "text-amber-600 dark:text-amber-400",
		};
	}
	if (normalized === "offline") {
		return {
			label: t("onboarding.securityBanner.statusOffline"),
			dotClass: "bg-red-500",
			textClass: "text-red-600 dark:text-red-400",
		};
	}
	return {
		label: t("onboarding.securityBanner.statusChecking"),
		dotClass: "bg-slate-400 animate-pulse",
		textClass: "text-[var(--foreground-muted)]",
	};
}

export const SecurityReminderBanner = React.memo(
	function SecurityReminderBanner({
		health,
		onSetup2FA,
		onDismiss,
	}: SecurityReminderBannerProps) {
		const { t } = useTranslation();
		const status = getStatusBadge(health, t);

		return (
			<div
				role="region"
				aria-label={t("onboarding.securityBanner.message")}
				data-testid="security-2fa-banner"
				className="w-full bg-[var(--surface)]/90 border-y border-[var(--border-subtle)] px-4 sm:px-6 py-2 z-30 shrink-0"
			>
				<div className="max-w-7xl mx-auto flex flex-wrap items-center justify-between gap-2 sm:gap-4">
					<div className="flex flex-wrap items-center gap-2.5 min-w-0">
						<ShieldCheck
							className="w-4 h-4 text-emerald-500 dark:text-emerald-400 shrink-0"
							aria-hidden="true"
						/>
						<span className="text-xs sm:text-sm text-[var(--foreground)]">
							{t("onboarding.securityBanner.message")}
						</span>
						<span
							role="status"
							aria-live="polite"
							aria-atomic="true"
							data-testid="security-banner-status"
							className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-[var(--surface-card)] border border-[var(--border-subtle)] font-mono text-[11px]"
						>
							<span
								className={`w-1.5 h-1.5 rounded-full ${status.dotClass}`}
								aria-hidden="true"
							/>
							<span className={status.textClass}>
								{t("onboarding.securityBanner.daemonLabel", {
									status: status.label,
								})}
							</span>
						</span>
					</div>

					<div className="flex items-center gap-2 sm:gap-3 shrink-0">
						<button
							type="button"
							onClick={onSetup2FA}
							data-testid="security-banner-setup-2fa-btn"
							className="px-3 py-1 rounded-lg border border-emerald-500/60 text-emerald-600 dark:text-emerald-400 font-mono text-xs font-medium hover:bg-emerald-500/10 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
						>
							{t("onboarding.securityBanner.setupCta")}
						</button>
						<button
							type="button"
							onClick={onDismiss}
							data-testid="security-banner-dismiss-btn"
							aria-label={t("onboarding.securityBanner.dismiss")}
							title={t("onboarding.securityBanner.dismiss")}
							className="p-1 rounded-lg text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
						>
							<X className="w-4 h-4" aria-hidden="true" />
						</button>
					</div>
				</div>
			</div>
		);
	},
);
