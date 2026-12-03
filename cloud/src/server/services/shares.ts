import type { Identity } from '../auth/access'
import type { Services } from '../context'
import * as shareDb from '../db/shares'
import { HttpError } from '../errors'
import { ULID_RE, decodeShareToken, newShareToken, sha256Hex, ulid } from '../../lib/ids'
import { SHARE_REQUEST_CANNOT_BE_REUSED, type CreateShareInput } from '../../lib/contracts'
import { shareJson } from './format'
import { requireReady } from './items'

export const DEFAULT_SHARE_TTL_SECONDS = 7 * 86_400

export async function createShare(
  svc: Services,
  who: Identity,
  itemId: string,
  input: CreateShareInput,
) {
  const now = svc.now()
  const ttl = input.expires_in_seconds === undefined ? DEFAULT_SHARE_TTL_SECONDS : input.expires_in_seconds
  const token = input.request_token ?? newShareToken()
  const tokenBytes = decodeShareToken(token)
  if (!tokenBytes) throw new HttpError('invalid_request', 'invalid share request token')
  const hash = await sha256Hex(tokenBytes)
  const allowDownload = input.allow_download === false ? 0 : 1
  let row = await shareDb.insertShare(svc.db, {
    id: ulid(now),
    item_id: itemId,
    token_hash: hash,
    created_at: now,
    created_by: who.identity,
    expires_at: ttl === null ? null : now + ttl * 1000,
    allow_download: allowDownload,
  })
  if (!row) {
    await requireReady(svc, itemId)
    row = await shareDb.getShareByHash(svc.db, hash)
    const storedTtl = row?.expires_at == null ? null : (row.expires_at - row.created_at) / 1000
    if (!input.request_token || !row || row.item_id !== itemId || row.created_by !== who.identity ||
        row.allow_download !== allowDownload || storedTtl !== ttl || row.revoked_at !== null ||
        (row.expires_at !== null && row.expires_at <= now)) {
      throw new HttpError('conflict', SHARE_REQUEST_CANNOT_BE_REUSED)
    }
  }
  return { share: shareJson(row), url: `${svc.shareOrigin}/s/${token}` }
}

export async function listShares(svc: Services, itemId: string) {
  await requireReady(svc, itemId)
  return { shares: (await shareDb.listSharesForItem(svc.db, itemId)).map(shareJson) }
}

export async function revokeShare(svc: Services, shareId: string): Promise<void> {
  if (!ULID_RE.test(shareId)) throw new HttpError('not_found', 'share not found')
  const row = await shareDb.getShare(svc.db, shareId)
  if (!row) throw new HttpError('not_found', 'share not found')
  await shareDb.revokeShare(svc.db, shareId, svc.now())
}

/**
 * Resolve a presented token to a live share. A malformed token is rejected before D1 is
 * touched. Unknown, revoked and expired tokens are indistinguishable (all null).
 */
export async function resolveShare(svc: Services, token: string) {
  const bytes = decodeShareToken(token)
  if (!bytes) return null
  const found = await shareDb.findByTokenHash(svc.db, await sha256Hex(bytes))
  if (!found) return null
  if (found.revoked_at !== null) return null
  if (found.expires_at !== null && found.expires_at <= svc.now()) return null
  return found
}
