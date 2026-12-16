import { useTranslation } from "react-i18next";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, body } from "../../api/client";
import { stamp } from "../../format";
import { Badge } from "@/components/ui/badge";
import { ConfirmButton, Failure, Loading } from "../../ui";

/** Addresses blocked after repeated failed sign-ins, with a way to lift each one. Admin-only. */
export function IpBlocks() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const blocks = useQuery({
    queryKey: ["security", "ip-blocks"],
    queryFn: () => body(api.GET("/api/v1/security/ip-blocks")),
  });
  const unblock = useMutation({
    mutationFn: (address: string) =>
      body(api.DELETE("/api/v1/security/ip-blocks/{address}", { params: { path: { address } } })),
    onSuccess: () => {
      toast.success(t("settings.access.ip_block.unblocked"));
      void client.invalidateQueries({ queryKey: ["security", "ip-blocks"] });
    },
  });
  return (
    <div className="space-y-2">
      {blocks.isPending && <Loading />}
      {blocks.isError && <Failure error={blocks.error} />}
      {blocks.data?.length === 0 && (
        <p className="text-muted-foreground text-sm">{t("settings.access.ip_block.empty")}</p>
      )}
      {blocks.data && blocks.data.length > 0 && (
        <ul className="divide-border divide-y">
          {blocks.data.map((b) => (
            <li key={b.address} className="flex flex-wrap items-center gap-3 py-2">
              <span className="min-w-0 flex-1 font-mono text-sm break-all">{b.address}</span>
              <span className="text-muted-foreground text-xs">
                {t("settings.access.ip_block.failures", { count: b.failed_count })}
              </span>
              <Badge variant="secondary">
                {b.blocked_until == null
                  ? t("settings.access.ip_block.until_lifted")
                  : t("settings.access.ip_block.until", { when: stamp(b.blocked_until) })}
              </Badge>
              <ConfirmButton
                label={t("settings.access.ip_block.unblock", { address: b.address })}
                icon={<Trash2 />}
                variant="outline"
                size="icon-sm"
                title={t("settings.access.ip_block.unblock_title", { address: b.address })}
                message={t("settings.access.ip_block.unblock_message")}
                confirm={t("settings.access.ip_block.unblock_confirm")}
                onConfirm={() => unblock.mutate(b.address)}
              />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
