import { Trans, useTranslation } from "react-i18next";
import { ExternalLink } from "lucide-react";
import type { MessageKey } from "../../i18n";
import { Button } from "@/components/ui/button";
import { Field } from "../../ui";

export const API_DOCS = "https://www.infinidysk.com/v2/reference/api/";

/**
 * Where scripts find the admin API: the docs, the OpenAPI spec and, when on, the API browser.
 * `browser` is undefined while the status loads, so neither the button nor the hint flashes.
 */
export function ApiReference({ browser }: { browser: boolean | undefined }) {
  const { t } = useTranslation();
  const links: { href: string; text: MessageKey }[] = [
    { href: API_DOCS, text: "settings.access.api.docs" },
    { href: "/api/v1/openapi.json", text: "settings.access.api.spec" },
  ];
  // t("settings.access.api.browser")
  if (browser) links.push({ href: "/api/v1/docs", text: "settings.access.api.browser" });
  return (
    <Field
      label={t("settings.access.api.label")}
      hint={
        browser === false ? (
          <Trans i18nKey="settings.access.api.hint_no_browser" components={{ code: <code /> }} />
        ) : (
          <Trans i18nKey="settings.access.api.hint" components={{ code: <code /> }} />
        )
      }
    >
      <div className="flex flex-wrap gap-2">
        {links.map(({ href, text }) => (
          <Button key={href} variant="outline" size="sm" asChild>
            <a href={href} target="_blank" rel="noreferrer">
              <ExternalLink />
              {t(text)}
            </a>
          </Button>
        ))}
      </div>
    </Field>
  );
}
