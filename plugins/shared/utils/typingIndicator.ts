import { addChannelToolbarButton, updateHeaderBarButton } from "@api/HeaderBar";
import { ChannelStore, RelationshipStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { roleColors } from "@utils/roleColor";

interface Typist {
    id: string;
    channel: string;
    name: string;
    expires: number;
    color?: string;
}

interface Options {
    currentOnly: boolean;
    current: boolean;
    self?: boolean;
    blocked?: boolean;
    ignored?: boolean;
    muted?: boolean;
    avatars: boolean;
    dots?: boolean;
    names?: boolean;
    roleColors?: boolean;
}

export function typingIndicator(options: () => Options) {
    const users = new Map<string, Typist>();
    let remove: (() => void) | undefined;
    let timer: number | undefined;
    let previous = "";

    function render() {
        if (timer !== undefined) clearTimeout(timer);
        timer = undefined;
        const now = Date.now();
        let expiry = Infinity;
        for (const [key, user] of users) {
            if (user.expires <= now) users.delete(key);
            else expiry = Math.min(expiry, user.expires);
        }
        if (users.size) timer = setTimeout(render, expiry - now);
        const config = options();
        const active = SelectedChannelStore.getChannelId();
        const visible = [...users.values()].filter(user => user.channel === active ? config.current : !config.currentOnly);
        const latest = visible.at(-1);
        if (!latest) {
            remove?.();
            remove = undefined;
            previous = "";
            return;
        }
        const group = visible.filter(user => user.channel === latest.channel);
        const children: Equicord.UiNode[] = [];
        if (config.avatars) {
            for (const user of group.slice(0, 3)) children.push({ type: "avatar", userId: user.id, name: user.name, size: 18 });
        }
        const channel = ChannelStore.getChannel(latest.channel);
        const where = latest.channel === active ? "" : " in " + String(channel?.name || "DM").slice(0, 24);
        const who = group.length === 1 ? latest.name : config.names && group.length <= 3
            ? group.map(user => user.name).join(", ") : group.length + " people";
        const text = who.slice(0, 42) + (group.length === 1 ? " is" : " are") + " typing" + where + (config.dots ? "..." : "");
        if (group.length > 1 && group.length <= 3 && config.names && group.some(user => user.color)) {
            for (const [index, user] of group.entries()) {
                children.push({ type: "text", text: user.name.slice(0, 14) + (index + 1 < group.length ? "," : ""), size: 12, color: user.color ?? "muted" });
            }
            children.push({ type: "text", text: "are typing" + where + (config.dots ? "..." : ""), size: 12, color: "muted" });
        } else {
            children.push({ type: "text", text, size: 12, color: group.length === 1 ? latest.color ?? "muted" : "muted" });
        }
        const node: Equicord.UiNode = { type: "row", align: "center", gap: 4, children };
        const meta = { node, channelId: config.currentOnly ? latest.channel : undefined };
        const key = JSON.stringify(meta);
        if (key === previous) return;
        previous = key;
        if (remove) updateHeaderBarButton("typing", meta);
        else remove = addChannelToolbarButton("typing", meta);
    }

    function stop() {
        users.clear();
        render();
    }

    return {
        stop,
        onReady: stop,
        gateway: {
            TYPING_START(data: Record<string, any>) {
                const { user_id: id, channel_id: channel } = data;
                if (typeof id !== "string" || typeof channel !== "string") return;
                const config = options();
                if (config.currentOnly && channel !== SelectedChannelStore.getChannelId()) return;
                if (!config.self && id === UserStore.getCurrentUser()?.id) return;
                const relationship = RelationshipStore.getRelationship(id);
                if (!config.blocked && relationship?.type === 2) return;
                if (!config.ignored && relationship?.user_ignored) return;
                if (!config.muted && ChannelStore.getChannel(channel)?.muted) return;
                const user = data.member?.user ?? UserStore.getUser(id);
                const name = String(data.member?.nick || user?.global_name || user?.username || "Someone").slice(0, 32);
                const key = channel + ":" + id;
                users.delete(key);
                if (users.size >= 64) users.delete(users.keys().next().value!);
                const color = config.roleColors && typeof data.guild_id === "string"
                    ? roleColors(data.guild_id)(id, Array.isArray(data.member?.roles) ? data.member.roles : undefined)
                    : undefined;
                users.set(key, { id, channel, name, color, expires: Date.now() + 10000 });
                render();
            },
            MESSAGE_CREATE(data: Record<string, any>) {
                if (users.delete(data.channel_id + ":" + data.author?.id)) render();
            },
        },
    };
}
