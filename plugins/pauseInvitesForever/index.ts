import { addContextMenuItem } from "@api/ContextMenu";
import { RestAPI } from "@api/RestAPI";
import { GuildStore, PermissionStore } from "@api/Stores";
import { Devs, PermissionsBits } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";

let removeMenu: (() => void) | null = null;

async function resolveGuildFeatures(guildId: string): Promise<string[]> {
    const stored = GuildStore.getGuild(guildId)?.features;
    if (Array.isArray(stored)) return stored.map(String);
    const { body } = await RestAPI.get<{ features?: unknown }>(`/guilds/${guildId}`);
    return Array.isArray(body?.features) ? body.features.map(String) : [];
}

async function toggleInvites(guildId: string): Promise<void> {
    const features = new Set(await resolveGuildFeatures(guildId));
    const pause = !features.delete("INVITES_DISABLED");
    if (pause) features.add("INVITES_DISABLED");
    await RestAPI.patch({ url: `/guilds/${guildId}`, body: { features: [...features] } });
    showToast?.(pause ? "Paused invites indefinitely." : "Resumed invites.", "success");
}

definePlugin({
    name: "PauseInvitesForever",
    description: "Brings back the option to pause invites indefinitely that stupid Discord removed.",
    authors: [Devs.Dolfies, Devs.amia],
    isVencord: true,
    tags: ["Servers"],

    start() {
        removeMenu = addContextMenuItem("guild-context", {
            id: "vc-pause-invites-forever",
            label: "Pause / Resume Invites Forever",
            icon: "icons/Pause.svg",
            onClick(event) {
                const guildId = event.guildId;
                if (!guildId || !PermissionStore.can(PermissionsBits.MANAGE_ROLES, GuildStore.getGuild(guildId))) return;
                toggleInvites(guildId).catch(() => showToast?.("Failed to update guild invite pause state.", "danger"));
            },
        });
    },

    stop() {
        removeMenu?.();
        removeMenu = null;
    },
});
