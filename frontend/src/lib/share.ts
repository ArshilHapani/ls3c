import { objectUrl } from "../api";
import type { ObjectItem } from "../types";

export async function shareOrDownload(bucket: string, item: ObjectItem): Promise<void> {
  const dlUrl = objectUrl(bucket, item.key, true);
  if (navigator.share) {
    try {
      const res = await fetch(objectUrl(bucket, item.key));
      const blob = await res.blob();
      const file = new File([blob], item.name, {
        type: blob.type || "application/octet-stream",
      });
      if (navigator.canShare && navigator.canShare({ files: [file] })) {
        await navigator.share({ files: [file], title: item.name });
        return;
      }
    } catch (err) {
      if (err instanceof Error && err.name === "AbortError") return;
    }
  }
  const a = document.createElement("a");
  a.href = dlUrl;
  a.download = item.name;
  document.body.appendChild(a);
  a.click();
  a.remove();
}
