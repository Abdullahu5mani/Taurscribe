import "./Logo.css";

/**
 * Taurscribe mark: a pen nib whose slit is a voice waveform (speech → writing),
 * drawn flat in the theme's ink (`--logo-nib`) with a vermilion ink hole.
 *
 *  - variant "full": five bars, breather hole and slit (intro, large sizes)
 *  - variant "small": three bolder bars, for 16–24 px (title bar)
 *  - animate: plays the intro (nib rises, bars grow like a voice level, the
 *    slit draws down). Changing `replayKey` replays it.
 */
export function Logo({
  size = 24,
  variant = "full",
  animate = false,
  replayKey,
  className = "",
}: {
  size?: number;
  variant?: "full" | "small";
  animate?: boolean;
  replayKey?: number | string;
  className?: string;
}) {
  const bars = variant === "full"
    ? [[24, 19, 23], [28, 15, 27], [32, 12, 30], [36, 15, 27], [40, 19, 23]]
    : [[26, 17, 25], [32, 12, 30], [38, 17, 25]];
  return (
    <svg
      id="logo-taurscribe"
      data-testid="logo-taurscribe"
      key={replayKey}
      className={`ts-logo${animate ? " ts-logo--animate" : ""} ${className}`}
      width={size}
      height={size}
      viewBox="0 0 64 64"
      role="img"
      aria-label="Taurscribe"
    >
      <path
        className="ts-logo-nib"
        d="M21 6H43C45.2 6 47 7.8 47 10V25.5C47 30.5 44.2 34.2 40.6 38.6L32.9 57.6C32.6 58.4 31.4 58.4 31.1 57.6L23.4 38.6C19.8 34.2 17 30.5 17 25.5V10C17 7.8 18.8 6 21 6Z"
        fill="var(--logo-nib, currentColor)"
      />
      <g stroke="var(--logo-cut, #1c1b19)" strokeWidth={variant === "full" ? 2.7 : 4} strokeLinecap="round">
        {bars.map(([x, y1, y2], i) => (
          <line
            key={x}
            className="ts-logo-bar"
            style={{ animationDelay: `${380 + i * 70}ms`, transformOrigin: `${x}px 21px` }}
            x1={x} y1={y1} x2={x} y2={y2}
          />
        ))}
      </g>
      {variant === "full" && (
        <>
          <circle className="ts-logo-hole" cx="32" cy="37" r="3" fill="var(--brand, #d9472b)" />
          <line className="ts-logo-slit" x1="32" y1="39" x2="32" y2="54" stroke="var(--logo-cut, #1c1b19)" strokeWidth="1.8" strokeLinecap="round" pathLength={1} />
        </>
      )}
    </svg>
  );
}
