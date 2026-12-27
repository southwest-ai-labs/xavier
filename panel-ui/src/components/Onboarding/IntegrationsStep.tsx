import { Send } from "lucide-react";
import { useTranslation } from "../../i18n";

export interface IntegrationsStepProps {
	token: string;
	onChangeToken: (val: string) => void;
}

export function IntegrationsStep({
	token,
	onChangeToken,
}: IntegrationsStepProps) {
	const { t } = useTranslation();

	return (
		<div className="space-y-4">
			<div className="bg-[var(--surface-card)] p-5 border border-[var(--border-subtle)] rounded-xl space-y-3">
				<label
					htmlFor="telegram-token"
					className="text-sm font-medium text-[var(--foreground)] flex items-center gap-2"
				>
					<Send
						className="w-4 h-4 text-emerald-500 dark:text-emerald-400"
						aria-hidden="true"
					/>
					{t("onboarding.telegram.label")}
				</label>
				<input
					id="telegram-token"
					data-testid="onboarding-telegram-token-input"
					type="password"
					value={token}
					onChange={(e) => onChangeToken(e.target.value)}
					placeholder={t("onboarding.telegram.placeholder")}
					className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-lg px-3 py-2.5 text-sm text-[var(--foreground)] font-mono placeholder:text-[var(--foreground-muted)]/60 focus:outline-none focus:border-emerald-500 focus:ring-1 focus:ring-emerald-500 transition-colors"
				/>
				<p className="text-xs text-[var(--foreground-muted)] leading-relaxed">
					{t("onboarding.telegram.helper")}
				</p>
			</div>
		</div>
	);
}
