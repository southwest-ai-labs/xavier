import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SecurityReminderBanner } from "../src/components/Onboarding/SecurityReminderBanner";
import { setLocale } from "../src/i18n";

describe("SecurityReminderBanner", () => {
	beforeEach(() => {
		localStorage.clear();
		setLocale("en");
	});

	afterEach(() => {
		cleanup();
		setLocale("en");
	});

	it("renders localized English copy with live daemon status and no hardcoded model string", () => {
		const onSetup2FA = vi.fn();
		const onDismiss = vi.fn();

		render(
			<SecurityReminderBanner
				health="online"
				onSetup2FA={onSetup2FA}
				onDismiss={onDismiss}
			/>,
		);

		expect(
			screen.getByText("Protect your local node with two-factor authentication"),
		).toBeInTheDocument();
		expect(screen.getByTestId("security-banner-status")).toHaveTextContent(
			"Daemon: Online",
		);
		expect(screen.queryByText(/Gemma 2 768d/i)).not.toBeInTheDocument();
		expect(
			screen.getByTestId("security-banner-setup-2fa-btn"),
		).toHaveTextContent("Set up 2FA");
	});

	it("renders localized Spanish copy when xavier_locale is set to es", () => {
		setLocale("es");
		render(
			<SecurityReminderBanner
				health="offline"
				onSetup2FA={vi.fn()}
				onDismiss={vi.fn()}
			/>,
		);

		expect(
			screen.getByText("Protege tu nodo local con autenticación en dos pasos"),
		).toBeInTheDocument();
		expect(screen.getByTestId("security-banner-status")).toHaveTextContent(
			"Daemon: Sin conexión",
		);
		expect(
			screen.getByTestId("security-banner-setup-2fa-btn"),
		).toHaveTextContent("Configurar 2FA");
	});

	it("invokes onSetup2FA and onDismiss handlers when clicked", () => {
		const onSetup2FA = vi.fn();
		const onDismiss = vi.fn();

		render(
			<SecurityReminderBanner
				health="ok"
				onSetup2FA={onSetup2FA}
				onDismiss={onDismiss}
			/>,
		);

		fireEvent.click(screen.getByTestId("security-banner-setup-2fa-btn"));
		expect(onSetup2FA).toHaveBeenCalledTimes(1);

		fireEvent.click(screen.getByTestId("security-banner-dismiss-btn"));
		expect(onDismiss).toHaveBeenCalledTimes(1);
	});
});
