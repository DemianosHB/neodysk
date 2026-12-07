import { defineConfig, recommendedAcceptedAttributes } from "i18next-cli";

// The checks behind `npm run i18n` (DESIGN.md › Translations). They read the English catalog only, so a feature
// never waits for a translation, and they never write a file.
export default defineConfig({
  locales: ["en"],
  extract: {
    input: ["src/**/*.{ts,tsx}"],
    output: "src/locales/{{language}}/{{namespace}}.json",
    // A new English key is never written into another language as an empty entry.
    omitMissingKeys: true,
  },
  lint: {
    // Our own components count too, with the props that carry their text.
    acceptedTags: "all",
    acceptedAttributes: [...recommendedAcceptedAttributes, "hint", "message", "confirm", "submit", "empty", "add", "expected"],
    // Files whose text is not converted to message IDs yet. A conversion deletes its files from this list.
    ignore: [
      "src/api/client.ts",
      "src/api/fork.ts",
      "src/api/schema.d.ts",
      "src/components/ui/alert-dialog.tsx",
      "src/components/ui/alert.tsx",
      "src/components/ui/badge.tsx",
      "src/components/ui/button.tsx",
      "src/components/ui/card.tsx",
      "src/components/ui/checkbox.tsx",
      "src/components/ui/collapsible.tsx",
      "src/components/ui/dialog.tsx",
      "src/components/ui/dropdown-menu.tsx",
      "src/components/ui/input.tsx",
      "src/components/ui/label.tsx",
      "src/components/ui/select.tsx",
      "src/components/ui/separator.tsx",
      "src/components/ui/sheet.tsx",
      "src/components/ui/skeleton.tsx",
      "src/components/ui/slider.tsx",
      "src/components/ui/sonner.tsx",
      "src/components/ui/switch.tsx",
      "src/components/ui/table.tsx",
      "src/components/ui/tag-input.tsx",
      "src/components/ui/textarea.tsx",
      "src/components/ui/toggle-group.tsx",
      "src/components/ui/toggle.tsx",
      "src/components/ui/tooltip.tsx",
      "src/lib/field.ts",
      "src/lib/utils.ts",
      "src/library.tsx",
      "src/live.ts",
      "src/pages/arr.tsx",
      "src/pages/fork-settings.tsx",
      "src/pages/performance.tsx",
      "src/pages/provider-sheet.tsx",
      "src/pages/provider-test-dialog.tsx",
      "src/pages/providers.tsx",
      "src/pages/settings.tsx",
      "src/pages/v1-behavior-settings.tsx",
      "src/pages/warden.tsx",
      "src/pages/watchtower.tsx",
      "src/theme.ts",
    ],
  },
});
