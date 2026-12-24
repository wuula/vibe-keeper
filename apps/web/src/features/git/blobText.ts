/** Decodes Git blob bytes as UTF-8 (lossy), dropping a byte-order mark. */
export function decodeBase64Text(base64: string): string {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  const text = new TextDecoder("utf-8").decode(bytes);
  return text.startsWith("﻿") ? text.slice(1) : text;
}
