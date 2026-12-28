import { renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { useDocumentTitle } from "./useDocumentTitle";

afterEach(() => {
	document.title = "Xavier Panel";
});

describe("useDocumentTitle", () => {
	it("formats the document title as <View> - Xavier Panel", () => {
		const { rerender } = renderHook(({ title }) => useDocumentTitle(title), {
			initialProps: { title: "Chat" },
		});

		expect(document.title).toBe("Chat - Xavier Panel");

		rerender({ title: "Operations" });
		expect(document.title).toBe("Operations - Xavier Panel");

		rerender({ title: "Sign In" });
		expect(document.title).toBe("Sign In - Xavier Panel");
	});

	it("falls back to suffix when title is blank", () => {
		renderHook(() => useDocumentTitle("   "));
		expect(document.title).toBe("Xavier Panel");
	});
});
