import formats from './content_types.json'

/** Allowed upload types and their fixed object-key extensions (never taken from filenames). */
const CONTENT_TYPES: Readonly<Record<string, readonly string[]>> = formats

export function extensionFor(contentType: string): string | null {
  return Object.hasOwn(CONTENT_TYPES, contentType) ? CONTENT_TYPES[contentType]?.[0] ?? null : null
}

export function isVideo(contentType: string): boolean {
  return contentType.startsWith('video/')
}
