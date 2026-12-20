import { addChannelToolbarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { UserStore, VoiceStateStore } from "@api/Stores";
import { definePluginSettings } from "@api/Settings";
import { Devs, EquicordDevs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    format: {
        type: OptionType.SELECT,
        description: "Compact or human readable format:",
        options: [
            { label: "30:23:00:42", value: "stopwatch", default: true },
            { label: "30d 23h 00m 42s", value: "human" },
        ],
    },
    allCallTimers: {
        type: OptionType.BOOLEAN,
        description: "Add call timer to all users in a server voice channel",
        restartNeeded: true,
        default: false,
    },
    showWithoutHover: {
        type: OptionType.BOOLEAN,
        description: "Always show the timer without needing to hover",
        restartNeeded: true,
        default: false,
    },
    showRoleColor: {
        type: OptionType.BOOLEAN,
        description: "Show the user's role color (if this plugin in enabled)",
        restartNeeded: false,
        default: false,
    },
    trackSelf: {
        type: OptionType.BOOLEAN,
        description: "Also track yourself",
        restartNeeded: false,
        default: false,
    },
    showSeconds: {
        type: OptionType.BOOLEAN,
        description: "Show seconds in the timer",
        restartNeeded: false,
        default: false,
    },
    watchLargeGuilds: {
        type: OptionType.BOOLEAN,
        description: "Track users in large guilds. This may cause lag if you're in a lot of large guilds with active voice users. Tested with up to 2000 active voice users with no issues.",
        restartNeeded: true,
        default: false,
    },
    showInHoverCard: {
        type: OptionType.BOOLEAN,
        description: "Show how long a user has been connected when hovering over them in a voice channel",
        default: true,
        restartNeeded: true,
    },
});

const buttonId = "call-duration";
let removeButton: (() => void) | undefined;
let timer: number | undefined;
let channel: string | undefined;
let joined = 0;
let expanded = false;
const members = new Map<string, number>();

function duration(ms: number): string {
    const total = Math.max(0, Math.floor(ms / 1000));
    const h = Math.floor(total / 3600);
    const m = Math.floor(total / 60) % 60;
    const s = total % 60;
    if (settings.store.format === "human") {
        return [h && h + "h", m + "m", settings.store.showSeconds && s + "s"].filter(Boolean).join(" ");
    }
    const parts = [h, m];
    if (settings.store.showSeconds) parts.push(s);
    return parts.map(n => String(n).padStart(2, "0")).join(":");
}

function render() {
    if (!channel) return;
    if (timer !== undefined) clearTimeout(timer);
    const now = Date.now();
    const label = duration(now - joined);
    let popout: Equicord.UiNode | null = null;
    if (expanded) {
        const children: Equicord.UiNode[] = [{ type: "heading", title: "Call duration " + label }];
        for (const [id, since] of members) {
            const user = UserStore.getUser(id);
            children.push({ type: "text", text: (user?.global_name || user?.username || id) + "  " + duration(now - since) });
        }
        popout = { type: "stack", gap: 6, children };
    }
    const meta = { label, showLabel: true, popout };
    if (removeButton) updateHeaderBarButton(buttonId, meta);
    else removeButton = addChannelToolbarButton(buttonId, {
        ...meta,
        onClick() {
            expanded = !expanded;
            render();
        },
    });
    const interval = settings.store.showSeconds ? 1000 : 60000;
    timer = setTimeout(render, interval - Math.max(0, now - joined) % interval);
}

function disconnect() {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    removeButton?.();
    removeButton = undefined;
    channel = undefined;
    expanded = false;
    members.clear();
}

function voiceState(data: Record<string, any>) {
    const me = UserStore.getCurrentUser()?.id;
    const id = data?.user_id;
    if (!me || typeof id !== "string") return;
    if (id === me && channel !== data.channel_id) {
        disconnect();
        if (typeof data.channel_id !== "string") return;
        channel = data.channel_id;
        joined = Date.now();
        if (settings.store.allCallTimers) {
            for (const state of VoiceStateStore.getVoiceStatesForChannel(data.channel_id)) {
                if (typeof state.user_id === "string" && state.user_id !== me && members.size < 64) members.set(state.user_id, joined);
            }
        }
        if (settings.store.trackSelf) members.set(me, joined);
        render();
        return;
    }
    if (!channel || !settings.store.allCallTimers || id === me) return;
    if (data.channel_id === channel) {
        if (members.has(id) || members.size >= 64) return;
        members.set(id, Date.now());
    } else if (!members.delete(id)) return;
    if (expanded) render();
}

function syncVoice() {
    const me = UserStore.getCurrentUser()?.id;
    const state = me && VoiceStateStore.getVoiceStateForUser(me);
    if (state) voiceState(state);
    else disconnect();
}

definePlugin({
    name: "CallTimer",
    description: "Add call timers for all users in voice channels and in the connection status.",
    authors: [Devs.Ven, EquicordDevs.MaxHerbold, Devs.D3SOX],
    isVencord: true,
    isModified: true,
    tags: ["Voice", "Utility"],
    settings,
    start: syncVoice,
    stop: disconnect,
    gateway: {
        READY: syncVoice,
        VOICE_STATE_UPDATE: voiceState,
    },
});
