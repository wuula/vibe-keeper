import { useEffect, useState } from "react";
import { translate as t } from "../../i18n";
import { RemoteImageStore, type ImageRef } from "./remoteImages";

function Thumbnail({ scope, session, image, onRemove }: { scope: string | null; session: string; image: ImageRef; onRemove?: (id: string) => void }) {
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    let live = true;
    setUrl(undefined);
    if (scope) void new RemoteImageStore().get(scope, session, image.id).then(value => { if (live) setUrl(value); }).catch(() => undefined);
    return () => { live = false; };
  }, [scope, session, image.id]);
  return <figure className="remote-image">
    {url ? <img src={url} alt={image.name} /> : <span>{t("图片预览不可用")}</span>}
    <figcaption title={image.name}>{image.name}</figcaption>
    {onRemove ? <button type="button" className="text-button" aria-label={t("移除图片：{name}", { name: image.name })} onClick={() => onRemove(image.id)}>{t("移除")}</button> : null}
  </figure>;
}

export function RemoteImagePreview({ images, ...props }: { images?: ImageRef[]; scope: string | null; session: string; onRemove?: (id: string) => void }) {
  return images?.length ? <div className="remote-images">{images.map(image => <Thumbnail key={image.id} image={image} {...props} />)}</div> : null;
}
