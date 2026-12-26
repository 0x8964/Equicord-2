import { definePluginSettings } from "@api/Settings";
import { Devs, EquicordDevs } from "@utils/constants";
import { typingIndicator } from "@utils/typingIndicator";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showAvatars: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show avatars in the typing indicator",
    },
    showRoleColors: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show role colors in the typing indicator",
    },
    alternativeFormatting: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show a more useful message when several users are typing",
    },
    amITyping: {
        type: OptionType.BOOLEAN,
        default: false,
        restartNeeded: true,
        description: "Shows you if other people can see you typing",
    },
});

definePlugin({
    name: "TypingTweaks",
    description: "Show avatars and role colours in the typing indicator.",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.zt, Devs.sadan, EquicordDevs.MrDiamond],
    isVencord: true,
    isModified: true,
    settings,
    ...typingIndicator(() => ({
        currentOnly: true,
        current: true,
        self: settings.store.amITyping,
        avatars: settings.store.showAvatars,
        roleColors: settings.store.showRoleColors,
        names: settings.store.alternativeFormatting,
    })),
});
