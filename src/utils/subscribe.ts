/**
 * A listener set. Each module keeps its own state and decides when to notify;
 * this only adds, removes, and calls the listeners.
 */
export function createSubscribers<T>() {
    const listeners = new Set<(value: T) => void>();
    return {
        subscribe(listener: (value: T) => void) {
            listeners.add(listener);
            return () => { listeners.delete(listener); };
        },
        notify(value: T) {
            for (const listener of listeners) listener(value);
        },
        clear() { listeners.clear(); },
    };
}
