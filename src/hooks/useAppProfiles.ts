import { useEffect, useRef, useState } from "react";
import { Store } from "@tauri-apps/plugin-store";
import { validateProfiles, type AppProfile } from "../utils/appProfiles";
import { settingsStore } from "../settings";

export function useAppProfiles() {
  const [profiles, setProfiles] = useState<AppProfile[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);
  const profilesRef = useRef(profiles);
  profilesRef.current = profiles;
  const storeRef = useRef<Store | null>(null);
  const writing = useRef(Promise.resolve());
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    let active = true;
    settingsStore()
      .then(async (store) => {
        const saved = await store.get<unknown>("app_profiles");
        if (!active) return;
        storeRef.current = store;
        try {
          setProfiles(validateProfiles(saved ?? []));
          setError("");
        } catch (e) {
          setProfiles([]);
          setError(
            `Saved profiles are invalid: ${e}. Add profiles and Save to replace the invalid settings.`,
          );
        }
        setLoaded(true);
      })
      .catch((e) => {
        if (active) setError(`Could not load app profiles: ${e}`);
      });
    return () => {
      active = false;
      alive.current = false;
    };
  }, [reload]);
  const save = async (value: AppProfile[]) => {
    if (!loaded || !storeRef.current)
      throw new Error("App profiles are still loading.");
    const next = validateProfiles(value),
      store = storeRef.current;
    const operation = writing.current.then(async () => {
      await store.set("app_profiles", next);
      await store.save();
      if (alive.current) {
        setProfiles(next);
        profilesRef.current = next;
        setError("");
      }
    });
    writing.current = operation.catch(() => {});
    await operation;
  };
  return {
    profiles,
    profilesRef,
    loaded,
    error,
    save,
    retry: () => setReload((n) => n + 1),
  };
}
