import { expect, test } from "bun:test";
import { ErrorBoundary } from "../../src/components/ErrorBoundary";

const nodes = (root: any): any[] => !root || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const byId = (root: any, id: string) => nodes(root).find(n => n.props?.["data-testid"] === id);

test("a crashed view shows the error and a reload button instead of a blank window", () => {
    const boundary = new ErrorBoundary({ children: "app" });
    expect(boundary.render()).toBe("app");
    boundary.state = ErrorBoundary.getDerivedStateFromError(new Error("bad meeting row"));
    const screen = boundary.render();
    expect(byId(screen, "error-boundary-message").props.children).toBe("bad meeting row");
    expect(byId(screen, "error-boundary-reload")).toBeDefined();
});

test("the overlay's boundary renders nothing instead of a message", () => {
    const boundary = new ErrorBoundary({ children: "overlay", fallback: null });
    boundary.state = { error: new Error("x") };
    expect(boundary.render()).toBeNull();
});
