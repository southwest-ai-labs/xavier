import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { RefreshCw } from "lucide-react";
import React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import AppSidebar from "../src/components/AppSidebar";
import { MessagingConfigInner } from "../src/components/MessagingConfigModal";
import { IconButton } from "../src/components/ui/IconButton";

vi.mock("../src/auth/AuthProvider", () => {
	const state = {
		token: "test-token",
		user: { id: "1" },
		isAuthenticated: true,
		isVerifyingSession: false,
	};
	return {
		useAuthStore: Object.assign(
			(selector?: (s: typeof state) => unknown) =>
				selector ? selector(state) : state,
			{ getState: () => state },
		),
	};
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

describe("IconButton", () => {
	it("renders a native button with default type, aria-label, optional tooltip, and aria-hidden icon container", () => {
		const handleClick = vi.fn();
		const buttonRef = React.createRef<HTMLButtonElement>();

		render(
			<IconButton
				ref={buttonRef}
				label="Refresh leases"
				tooltip="Refresh Leases"
				onClick={handleClick}
			>
				<RefreshCw className="w-4 h-4" />
			</IconButton>,
		);

		const button = screen.getByRole("button", { name: "Refresh leases" });
		expect(button).toBeInTheDocument();
		expect(button).toHaveAttribute("type", "button");
		expect(button).toHaveAttribute("aria-label", "Refresh leases");
		expect(button).toHaveAttribute("title", "Refresh Leases");
		expect(buttonRef.current).toBe(button);

		const iconWrapper = button.querySelector('[aria-hidden="true"]');
		expect(iconWrapper).not.toBeNull();
		expect(iconWrapper?.querySelector("svg")).not.toBeNull();

		fireEvent.click(button);
		expect(handleClick).toHaveBeenCalledTimes(1);
	});

	it("omits title when tooltip is not provided and forwards native attributes", () => {
		render(
			<IconButton label="Remove widget" disabled aria-pressed={true}>
				<RefreshCw className="w-4 h-4" />
			</IconButton>,
		);

		const button = screen.getByRole("button", { name: "Remove widget" });
		expect(button).not.toHaveAttribute("title");
		expect(button).toBeDisabled();
		expect(button).toHaveAttribute("aria-pressed", "true");
	});
});

describe("MessagingConfigModal accessibility", () => {
	it("exposes dynamic accessible name and aria-pressed on password reveal toggle", () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => new Response(JSON.stringify({}), { status: 200 })),
		);

		render(<MessagingConfigInner initialTab="discord" />);

		const showBtn = screen.getByRole("button", {
			name: "Show Bot Token (optional)",
		});
		expect(showBtn).toHaveAttribute("aria-pressed", "false");
		expect(showBtn.querySelector('[aria-hidden="true"]')).not.toBeNull();

		const input = document.getElementById("input-bot_token") as HTMLInputElement;
		expect(input.type).toBe("password");

		fireEvent.click(showBtn);

		const hideBtn = screen.getByRole("button", {
			name: "Hide Bot Token (optional)",
		});
		expect(hideBtn).toHaveAttribute("aria-pressed", "true");
		expect(input.type).toBe("text");
	});

	it("exposes role=switch, aria-checked, and programmatic label on channel permission toggles", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => new Response(JSON.stringify({}), { status: 200 })),
		);

		render(<MessagingConfigInner initialTab="discord" />);

		fireEvent.click(screen.getByRole("button", { name: /Permissions/i }));

		const receiveSwitch = await screen.findByRole("switch", {
			name: "Receive Messages",
		});
		expect(receiveSwitch).toHaveAttribute("aria-checked", "true");
		expect(receiveSwitch.querySelector('div[aria-hidden="true"]')).not.toBeNull();

		fireEvent.click(receiveSwitch);

		await waitFor(() => {
			expect(receiveSwitch).toHaveAttribute("aria-checked", "false");
		});

		const allowCommandsSwitch = screen.getByRole("switch", {
			name: "Allow Commands",
		});
		expect(allowCommandsSwitch).toHaveAttribute("aria-checked", "false");
	});
});

describe("AppSidebar accessibility", () => {
	it("exposes aria-label in compact mode and omits aria-label in expanded mode", () => {
		const { rerender } = render(
			<AppSidebar
				activeView="chat"
				onSelectView={vi.fn()}
				onOpenSettings={vi.fn()}
				hasTraining={false}
				hasTelecom={false}
				collapsed={true}
				onToggleCollapse={vi.fn()}
				mobileOpen={false}
				onCloseMobile={vi.fn()}
			/>,
		);

		const compactChatBtn = screen.getByTestId("chat-tab");
		expect(compactChatBtn).toHaveAttribute("aria-label", "Chat");
		expect(compactChatBtn).toHaveAccessibleName("Chat");
		expect(
			screen.getByRole("button", { name: "Knowledge" }),
		).toBeInTheDocument();

		rerender(
			<AppSidebar
				activeView="chat"
				onSelectView={vi.fn()}
				onOpenSettings={vi.fn()}
				hasTraining={false}
				hasTelecom={false}
				collapsed={false}
				onToggleCollapse={vi.fn()}
				mobileOpen={false}
				onCloseMobile={vi.fn()}
			/>,
		);

		const expandedChatBtn = screen.getByTestId("chat-tab");
		expect(expandedChatBtn).not.toHaveAttribute("aria-label");
		expect(expandedChatBtn).toHaveAccessibleName("Chat");
	});
});
