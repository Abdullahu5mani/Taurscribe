// Theme before the first paint (see src/theme.ts); the overlay stays dark.
// A file rather than an inline script so the content security policy needs
// no 'unsafe-inline' for scripts.
(function () {
  var t = null;
  try { t = localStorage.getItem("taurscribe.appearance"); } catch (e) {}
  if (t !== "light" && t !== "dark") t = window.matchMedia && !window.matchMedia("(prefers-color-scheme: dark)").matches ? "light" : "dark";
  if (location.hash !== "#overlay") document.documentElement.dataset.theme = t;
})();
