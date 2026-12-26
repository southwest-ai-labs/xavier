import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import WalletView from "../src/components/WalletView";

vi.mock("../src/auth/AuthProvider", () => ({
	useAuthStore: () => ({ user: { id: "node_test", karma: 10 } }),
}));

it("shows an empty ledger instead of invented confirmed events", () => {
	render(<WalletView onClose={() => {}} />);
	expect(
		screen.getByText("Sin eventos registrados todavía."),
	).toBeInTheDocument();
	expect(screen.queryByText("Confirmado")).not.toBeInTheDocument();
});
