import { tracedLog } from './telemetry'
import type { Services } from './context'
import * as items from './db/items'
import { StorageError } from './storage/signer'

const STALE_MS = 24 * 60 * 60 * 1000
const BATCH = 200

async function abortMultipart(svc: Services, key: string, id: string): Promise<void> {
  try {
    await svc.signer.abortMultipart(key, id)
  } catch (error) {
    if (!(error instanceof StorageError) || error.code !== 'NoSuchUpload') throw error
  }
}

export async function cleanUpload(
  svc: Services, id: string, cutoff: number | null = null,
  created: { key: string; id: string } | null = null,
): Promise<boolean> {
  let row: items.ItemRow | null
  try {
    row = await items.claimUploadCleanup(svc.db, id, cutoff, created?.id ?? null)
  } catch (error) {
    // Creation has not returned signed URLs. If D1 cannot record the new ID, R2
    // can still abort it directly while we have the ID in hand.
    if (created) await abortMultipart(svc, created.key, created.id)
    throw error
  }
  if (!row) {
    if (created) await abortMultipart(svc, created.key, created.id)
    return false
  }
  if (row.upload_id) await abortMultipart(svc, row.object_key, row.upload_id)
  await svc.bucket.delete([row.object_key, row.thumb_key ?? `u/${row.id}/thumb.jpg`])
  await items.deleteItemAndShares(svc.db, row.id)
  return true
}

/** Drop stale pending uploads and retry incomplete cleanups. Ids-only logging. */
export async function runCleanup(svc: Services): Promise<{ removed: number; failed: number }> {
  const cutoff = svc.now() - STALE_MS
  const rows = await items.listCleanupCandidates(svc.db, cutoff, BATCH)
  let removed = 0
  let failed = 0
  for (const row of rows) {
    try {
      if (await cleanUpload(svc, row.id, cutoff)) removed++
    } catch {
      failed++
      tracedLog('error', 'cleanup failed')
    }
  }
  return { removed, failed }
}
