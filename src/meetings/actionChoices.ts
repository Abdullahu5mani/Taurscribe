import { useEffect, useState } from "react";
import { settingsStore } from "../settings/store";
import { log } from "../shared/log";

/** What counts as an action item besides requests and commitments. The fields
 *  are `action_extraction::Include`'s; the defaults are what the model does untold. */
export interface ActionChoices { group_suggestions: boolean; own_events: boolean; maybes: boolean }
export const DEFAULT_ACTION_CHOICES: ActionChoices = { group_suggestions: false, own_events: false, maybes: true };
export const ACTION_CHOICES_KEY = "meeting_action_choices";

/** The switches, as Settings and setup show them. */
export const ACTION_CHOICE_ROWS: { key: keyof ActionChoices; id: string; title: string; body: string }[] = [
  { key: "maybes", id: "maybes", title: "Maybes", body: "Plans that aren’t settled yet, like “I might send the deck tomorrow.”" },
  { key: "group_suggestions", id: "group-suggestions", title: "Suggestions to the group", body: "Ideas nobody took on, like “Someone should update the docs.”" },
  { key: "own_events", id: "own-events", title: "People’s own plans", body: "Their upcoming meetings, events and ongoing work, like “I’m presenting on Thursday.”" },
];

export async function loadActionChoices(): Promise<ActionChoices> {
  try {
    const saved = await (await settingsStore()).get<Partial<ActionChoices>>(ACTION_CHOICES_KEY);
    const pick = (key: keyof ActionChoices) => typeof saved?.[key] === "boolean" ? saved[key] : DEFAULT_ACTION_CHOICES[key];
    return { group_suggestions: pick("group_suggestions"), own_events: pick("own_events"), maybes: pick("maybes") };
  } catch { return DEFAULT_ACTION_CHOICES; }
}

/** The saved choices, and a setter that saves. */
export function useActionChoices(onSaved?: () => void) {
  const [choices, setChoices] = useState(DEFAULT_ACTION_CHOICES);
  useEffect(() => {
    let alive = true;
    void loadActionChoices().then(saved => { if (alive) setChoices(saved); });
    return () => { alive = false; };
  }, []);
  const choose = (key: keyof ActionChoices, on: boolean) => {
    const next = { ...choices, [key]: on };
    setChoices(next);
    void settingsStore()
      .then(async store => { await store.set(ACTION_CHOICES_KEY, next); await store.save(); onSaved?.(); })
      .catch(e => log.error("Failed to save the action item choices:", e));
  };
  return { choices, choose };
}
