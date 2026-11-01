// Lints the app's TypeScript/React source. Run with `bun run lint`.
import js from "@eslint/js";
import globals from "globals";
import reactHooks from "eslint-plugin-react-hooks";
import tseslint from "typescript-eslint";

export default tseslint.config(
    { ignores: ["dist", "dist-windows", "src-tauri", "node_modules", "archive", "target", "taurscribe-runtime", "scripts", "tests", "**/*.d.ts"] },
    {
        files: ["src/**/*.{ts,tsx}"],
        extends: [js.configs.recommended, ...tseslint.configs.recommended],
        languageOptions: { ecmaVersion: 2022, globals: globals.browser },
        linterOptions: { reportUnusedDisableDirectives: "error" },
        plugins: { "react-hooks": reactHooks },
        rules: {
            ...reactHooks.configs.recommended.rules,
            // Unused values are an error except deliberate `_`-prefixed ones.
            "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_", varsIgnorePattern: "^_", caughtErrors: "none" }],
            // Logging goes through src/utils/log.ts.
            "no-console": "error",
        },
    },
);
