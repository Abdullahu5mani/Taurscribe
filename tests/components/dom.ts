// A browser DOM (happy-dom) for component tests, which render real React.
// They run as their own `bun test tests/components`: the hook harness in
// tests/frontend replaces React for the whole process. The DOM stays for the
// whole run; each test file calls Testing Library's `cleanup` itself (a hook
// registered here would only apply to the first file that imports this).
import { GlobalRegistrator } from "@happy-dom/global-registrator";

if (!GlobalRegistrator.isRegistered) GlobalRegistrator.register();
