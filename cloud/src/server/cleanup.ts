import { tracedLog } from './telemetry'
import type { Services } from './context'
import * as items from './db/items'
import { StorageError } from './storage/signer'

const STALE_MS = 24 * 60 * 60 * 1000
const BATCH = 200

export async function cleanUpload(
  svc: Services, id: string, cutoff: number | null = null, uploadId: string | null = null,
): Promise<boolean> {
  const row = await items.claimUploadCleanup(svc.db, id, cutoff, uploadId)
  if (!row) return false
  if (row.upload_id) {
    try {
      await svc.signer.abortMultipart(row.object_key, row.upload_id)
    } catch (error) {
      if (!(error instanceof StorageError) || error.code !== 'NoSuchUpload') throw error
    }
  }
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
