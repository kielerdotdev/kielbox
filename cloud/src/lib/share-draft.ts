import { skipToken, type QueryClient } from '@tanstack/react-query'
import type { createShare } from '../functions/shares'
import { SHARE_REQUEST_CANNOT_BE_REUSED } from './contracts'
import { newShareToken } from './ids'

export type FreshShareLink = Awaited<ReturnType<typeof createShare>>
type ShareOptions = { expiry: number | null; allowDownload: boolean }
type ShareRequest = ShareOptions & { token: string }
export type ShareDraft =
  | { status: 'pending' | 'retry'; request: ShareRequest; expiresAt: number }
  | { status: 'ready'; link: FreshShareLink; expiresAt: number }

const RETENTION_MS = 10 * 60 * 1000
const DRAFT_KEY = ['share-draft'] as const
const expiryTimers = new WeakMap<QueryClient, Map<string, ReturnType<typeof setTimeout>>>()

export function shareDraftQuery(itemId: string) {
  return {
    queryKey: [...DRAFT_KEY, itemId] as const,
    queryFn: skipToken,
    staleTime: Infinity,
    gcTime: RETENTION_MS,
  } as const
}

function setDraft(client: QueryClient, itemId: string, draft: ShareDraft | null) {
  let timers = expiryTimers.get(client)
  if (!timers) {
    timers = new Map()
    expiryTimers.set(client, timers)
  }
  clearTimeout(timers.get(itemId))
  timers.delete(itemId)
  client.setQueryData<ShareDraft | null>(shareDraftQuery(itemId).queryKey, draft)
  if (draft) {
    timers.set(itemId, setTimeout(() => clearShareDraft(client, itemId), Math.max(0, draft.expiresAt - Date.now())))
  }
}

export function clearShareDraft(client: QueryClient, itemId: string, shareId?: string) {
  const draft = client.getQueryData<ShareDraft | null>(shareDraftQuery(itemId).queryKey)
  if (shareId && (draft?.status !== 'ready' || draft.link.share.id !== shareId)) return
  if (draft) setDraft(client, itemId, null)
  else {
    const timers = expiryTimers.get(client)
    clearTimeout(timers?.get(itemId))
    timers?.delete(itemId)
  }
}

export function clearShareDrafts(client: QueryClient) {
  for (const [[, itemId]] of client.getQueriesData({ queryKey: DRAFT_KEY })) {
    if (typeof itemId === 'string') clearShareDraft(client, itemId)
  }
}

export async function createShareDraft(
  client: QueryClient,
  itemId: string,
  options: ShareOptions,
  send: (request: ShareRequest) => Promise<FreshShareLink>,
): Promise<boolean> {
  const key = shareDraftQuery(itemId).queryKey
  let previous = client.getQueryData<ShareDraft | null>(key)
  if (previous && previous.expiresAt <= Date.now()) {
    clearShareDraft(client, itemId)
    previous = null
  }
  if (previous?.status === 'pending' || previous?.status === 'ready') return false

  const request = previous?.request ?? { ...options, token: newShareToken() }
  const expiresAt = previous?.expiresAt ?? Date.now() + RETENTION_MS
  setDraft(client, itemId, { status: 'pending', request, expiresAt })
  const pending = client.getQueryData(key)
  try {
    const link = await send(request)
    if (client.getQueryData(key) !== pending) return false
    // The creation timestamp and expiration use the same server clock.
    const issuedLifetime = link.share.expires_at === null ? Infinity : link.share.expires_at - link.share.created_at
    const keepUntil = Math.min(Date.now() + RETENTION_MS, expiresAt - RETENTION_MS + issuedLifetime)
    setDraft(client, itemId, { status: 'ready', link, expiresAt: keepUntil })
    return true
  } catch (error) {
    if (client.getQueryData(key) === pending) {
      if (error instanceof Error && error.message === SHARE_REQUEST_CANNOT_BE_REUSED) clearShareDraft(client, itemId)
      else setDraft(client, itemId, { status: 'retry', request, expiresAt })
    }
    throw error
  }
}
