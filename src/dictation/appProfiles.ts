export type ProfileStyle =
  "Default" | "Original" | "Verbatim" | "Clean" | "Formatted";
export interface AppProfile {
  id: string;
  name: string;
  pattern: string;
  enabled: boolean;
  style: ProfileStyle;
  vocabulary: string[];
}
const styles = new Set<ProfileStyle>([
  "Default",
  "Original",
  "Verbatim",
  "Clean",
  "Formatted",
]);

export function validateProfiles(value: unknown): AppProfile[] {
  if (!Array.isArray(value) || value.length > 50)
    throw new Error("Use up to 50 app profiles.");
  const ids = new Set<string>();
  return value.map((p: AppProfile) => {
    if (!p || typeof p.id !== "string" || !p.id || ids.has(p.id))
      throw new Error("Each profile needs a unique ID.");
    ids.add(p.id);
    if (
      typeof p.name !== "string" ||
      !p.name.trim() ||
      p.name.trim().length > 60
    )
      throw new Error("Profile names must be 1–60 characters.");
    if (
      typeof p.pattern !== "string" ||
      p.pattern.trim().length < 2 ||
      p.pattern.length > 120
    )
      throw new Error(
        "Enter at least two characters of an app name or window title.",
      );
    if (
      !styles.has(p.style) ||
      typeof p.enabled !== "boolean" ||
      !Array.isArray(p.vocabulary)
    )
      throw new Error("Invalid profile settings.");
    if (
      p.vocabulary.length > 200 ||
      p.vocabulary.some((w) => typeof w !== "string" || w.length > 120)
    )
      throw new Error(
        "Use up to 200 vocabulary entries, at most 120 characters each.",
      );
    const words = new Map<string, string>();
    for (const word of p.vocabulary)
      if (word.trim()) words.set(word.trim().toLocaleLowerCase(), word.trim());
    return {
      id: p.id,
      name: p.name.trim(),
      pattern: p.pattern.trim(),
      enabled: p.enabled,
      style: p.style,
      vocabulary: [...words.values()],
    };
  });
}

/** Explicit substring rules. The longest match wins; saved order breaks ties. */
export function matchAppProfile(
  profiles: AppProfile[],
  target: string,
): AppProfile | null {
  if (!target.trim()) return null;
  const lower = target.toLocaleLowerCase();
  return (
    profiles
      .filter(
        (p) =>
          p.enabled &&
          p.pattern.trim() &&
          lower.includes(p.pattern.toLocaleLowerCase()),
      )
      .sort((a, b) => b.pattern.length - a.pattern.length)[0] ?? null
  );
}
