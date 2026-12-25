/** The colors a computer can be given (COLORS in meeting_sync_devices.rs). */
export const DEVICE_COLORS = ["blue", "green", "orange", "purple", "pink", "teal", "yellow", "red"] as const;
export type DeviceColor = typeof DEVICE_COLORS[number];

export const DEVICE_COLOR_NAMES: Record<DeviceColor, string> = {
    blue: "Blue", green: "Green", orange: "Orange", purple: "Purple", pink: "Pink", teal: "Teal", yellow: "Yellow", red: "Red",
};

const isColor = (c: unknown): c is DeviceColor => typeof c === "string" && (DEVICE_COLORS as readonly string[]).includes(c);

/** Until someone picks one, each computer gets a steady color from its id. */
export function autoColor(id: string): DeviceColor {
    let h = 0;
    for (const ch of id) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
    return DEVICE_COLORS[h % DEVICE_COLORS.length];
}

export function deviceColor(device: { id: string; color?: string | null }): DeviceColor {
    return isColor(device.color) ? device.color : autoColor(device.id);
}

/** For a style attribute: the theme draws each name in its own shade. */
export const deviceColorVar = (c: DeviceColor) => `var(--device-${c})`;
