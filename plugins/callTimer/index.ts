import { addChannelToolbarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { ChannelStore, UserStore, VoiceStateStore } from "@api/Stores";
import { definePluginSettings } from "@api/Settings";
import { Devs, EquicordDevs } from "@utils/constants";
import { roleColors } from "@utils/roleColor";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    format: {
        onChange: () => render(),
        type: OptionType.SELECT,
        description: "Compact or human readable format:",
        options: [
            { label: "30:23:00:42", value: "stopwatch", default: true },
            { label: "30d 23h 00m 42s", value: "human" },
        ],
    },
    allCallTimers: {
        onChange: () => syncVoice(),
        type: OptionType.BOOLEAN,
        description: "Show other participants in the call timer popout.",
        default: false,
    },
    showWithoutHover: {
        type: OptionType.BOOLEAN,
        description: "Always show the timer without needing to hover",
        restartNeeded: true,
        default: false,
    },
    showRoleColor: {
        onChange: () => render(),
        type: OptionType.BOOLEAN,
        description: "Use role colors in the call timer popout.",
        restartNeeded: false,
        default: false,
    },
    trackSelf: {
        onChange: () => syncVoice(),
        type: OptionType.BOOLEAN,
        description: "Also track yourself",
        restartNeeded: false,
        default: false,
    },
    showSeconds: {
        onChange: () => render(),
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
        const guild = settings.store.showRoleColor && ChannelStore.getChannel(channel)?.guild_id;
        const color = guild ? roleColors(guild) : undefined;
        for (const [id, since] of members) {
            const user = UserStore.getUser(id);
            children.push({ type: "text", color: color?.(id), text: (user?.global_name || user?.username || id) + "  " + duration(now - since) });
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

function syncMembers(me: string, channelId: string) {
    const previous = new Map(members);
    members.clear();
    if (settings.store.allCallTimers) {
        const now = Date.now();
        for (const state of VoiceStateStore.getVoiceStatesForChannel(channelId)) {
            if (typeof state.user_id !== "string" || state.user_id === me) continue;
            members.set(state.user_id, previous.get(state.user_id) ?? now);
            if (members.size >= 64) break;
        }
    }
    if (settings.store.trackSelf) members.set(me, joined);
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
        syncMembers(me, data.channel_id);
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
    if (!me || !state) return disconnect();
    if (!channel || state.channel_id !== channel) return voiceState(state);
    syncMembers(me, channel);
    if (expanded) render();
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
    onReady: syncVoice,
    onReadySupplemental: syncVoice,
    gateway: {
        VOICE_STATE_UPDATE: voiceState,
    },
});
