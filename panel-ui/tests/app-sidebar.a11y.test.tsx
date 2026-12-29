import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import AppSidebar from "../src/components/AppSidebar";

afterEach(cleanup);

const baseProps = {
	activeView: "chat" as const,
	onSelectView: vi.fn(),
	onOpenSettings: vi.fn(),
	hasTraining: false,
	hasTelecom: false,
	onToggleCollapse: vi.fn(),
	mobileOpen: false,
	onCloseMobile: vi.fn(),
};

describe("AppSidebar accessibility", () => {
	it("exposes aria-label in compact mode and omits aria-label in expanded mode", () => {
		const { rerender } = render(<AppSidebar {...baseProps} collapsed={true} />);

		const compactChatBtn = screen.getByTestId("chat-tab");
		expect(compactChatBtn).toHaveAttribute("aria-label", "Chat");
		expect(compactChatBtn).toHaveAccessibleName("Chat");
		expect(screen.getByRole("button", { name: "Knowledge" })).toBeInTheDocument();

		rerender(<AppSidebar {...baseProps} collapsed={false} />);

		const expandedChatBtn = screen.getByTestId("chat-tab");
		expect(expandedChatBtn).not.toHaveAttribute("aria-label");
		expect(expandedChatBtn).toHaveAccessibleName("Chat");
	});
});
