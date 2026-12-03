import { tracedLog } from './telemetry'
import type { Services } from './context'
import * as items from './db/items'
import { StorageError } from './storage/signer'

const STALE_MS = 24 * 60 * 60 * 1000
const RETRY_DELAY_MS = 60 * 60 * 1000
const BATCH = 200
// A PUT that was already in flight can finish after deletion. Keep a second cleanup
// past the signed URL lifetime even after the initial delete appears to succeed.
export const STORAGE_RECHECK_MS = STALE_MS

export async function runStorageCleanup(svc: Services): Promise<number> {
  const due = await svc.db
    .prepare('SELECT object_key FROM storage_cleanup WHERE due_at <= ? ORDER BY due_at LIMIT ?')
    .bind(svc.now(), BATCH)
    .all<{ object_key: string }>()
  let failed = 0
  for (const { object_key } of due.results) {
    try {
      await svc.bucket.delete(object_key)
      await svc.db.prepare('DELETE FROM storage_cleanup WHERE object_key = ?').bind(object_key).run()
    } catch {
      failed++
      await svc.db.prepare('UPDATE storage_cleanup SET due_at = MAX(due_at, ?) WHERE object_key = ?')
        .bind(svc.now() + RETRY_DELAY_MS, object_key).run()
        .catch(() => undefined)
      tracedLog('error', 'deferred object cleanup failed')
    }
  }
  return failed
}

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
  await svc.bucket.delete([row.object_key, row.thumb_key ?? items.thumbObjectKey(row.id)])
  await items.retireItem(svc.db, row, svc.now() + STORAGE_RECHECK_MS)
  return true
}

/** Drop stale pending uploads and retry incomplete cleanups. Ids-only logging. */
export async function runCleanup(svc: Services): Promise<{ removed: number; failed: number }> {
  const cutoff = svc.now() - STALE_MS
  const rows = await items.listCleanupCandidates(svc.db, cutoff, BATCH)
  let removed = 0
  let failed = await runStorageCleanup(svc)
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
