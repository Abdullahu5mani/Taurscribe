import { Component, type ErrorInfo, type ReactNode } from "react";
import { log } from "../utils/log";

/**
 * Catches a render error below it so one broken view does not blank the whole
 * window: shows what went wrong and a Reload button instead. `fallback`
 * replaces that screen (the overlay shows nothing rather than a message).
 */
export class ErrorBoundary extends Component<{ children: ReactNode; fallback?: ReactNode }, { error: Error | null }> {
    state: { error: Error | null } = { error: null };

    static getDerivedStateFromError(error: Error) {
        return { error };
    }

    componentDidCatch(error: Error, info: ErrorInfo) {
        log.error("[UI] A view crashed:", error, info.componentStack);
    }

    render() {
        const { error } = this.state;
        if (!error) return this.props.children;
        if (this.props.fallback !== undefined) return this.props.fallback;
        return (
            <div id="error-boundary" role="alert" data-testid="error-boundary" style={{ padding: 32, maxWidth: 560, margin: "64px auto", color: "var(--text-primary, #ededef)", fontFamily: "inherit" }}>
                <h1 style={{ fontSize: 18, fontWeight: 600, margin: "0 0 8px" }}>Something went wrong</h1>
                <p style={{ margin: "0 0 16px", opacity: 0.8 }}>
                    This screen hit an error. Your recordings and settings are safe. Reload to continue.
                </p>
                <pre data-testid="error-boundary-message" style={{ whiteSpace: "pre-wrap", fontSize: 12, opacity: 0.6, margin: "0 0 16px" }}>{error.message}</pre>
                <button id="error-boundary-reload" type="button" data-testid="error-boundary-reload" className="ghost-btn" onClick={() => window.location.reload()}>
                    Reload
                </button>
            </div>
        );
    }
}
