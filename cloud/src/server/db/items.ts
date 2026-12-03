/** All SQL for items. Prepared statements with bound values only. */

export type ItemStatus = 'pending' | 'ready'
import type { Kind } from '../../lib/format'

export type ItemKind = Kind

export interface ItemRow {
  id: string
  status: ItemStatus
  kind: ItemKind
  title: string
  filename: string
  content_type: string
  size: number
  object_key: string
  thumb_key: string | null
  width: number | null
  height: number | null
  duration_ms: number | null
  captured_at: number
  created_at: number
  created_by: string
  favorite: number
  upload_id: string | null
  part_size: number | null
  cleanup_requested: number
  thumb_requested: number
}

export type NewItem = Omit<ItemRow, 'thumb_key' | 'favorite' | 'status' | 'cleanup_requested'>

export async function insertPending(db: D1Database, item: NewItem): Promise<void> {
  await db
    .prepare(
      `INSERT INTO items (id, status, kind, title, filename, content_type, size, object_key,
         width, height, duration_ms, captured_at, created_at, created_by, upload_id, part_size, thumb_requested)
       VALUES (?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
    )
    .bind(
      item.id,
      item.kind,
      item.title,
      item.filename,
      item.content_type,
      item.size,
      item.object_key,
      item.width,
      item.height,
      item.duration_ms,
      item.captured_at,
      item.created_at,
      item.created_by,
      item.upload_id,
      item.part_size,
      item.thumb_requested,
    )
    .run()
}

export async function setUploadId(db: D1Database, id: string, uploadId: string, partSize: number): Promise<void> {
  await db.prepare(`UPDATE items SET upload_id = ?, part_size = ? WHERE id = ?`).bind(uploadId, partSize, id).run()
}

export async function getItem(db: D1Database, id: string): Promise<ItemRow | null> {
  return await db.prepare(`SELECT * FROM items WHERE id = ?`).bind(id).first<ItemRow>()
}

export const thumbObjectKey = (id: string) => `u/${id}/thumb.jpg`

export async function markReady(db: D1Database, id: string, thumbKey: string | null, recheckAt: number): Promise<ItemRow | null> {
  const publish = db.prepare(`UPDATE items SET status = 'ready', upload_id = NULL, thumb_key = ?
                             WHERE id = ? AND status = 'pending' AND cleanup_requested = 0 RETURNING *`)
    .bind(thumbKey, id)
  if (thumbKey) return publish.first<ItemRow>()

  const [result] = await db.batch<ItemRow>([
    publish,
    db.prepare(`INSERT INTO storage_cleanup (object_key, due_at)
                SELECT ?, ? FROM items WHERE id = ? AND status = 'ready' AND thumb_requested = 1 AND thumb_key IS NULL
                ON CONFLICT(object_key) DO NOTHING`).bind(thumbObjectKey(id), recheckAt, id),
  ])
  return result?.results[0] ?? null
}

export async function claimUploadCleanup(
  db: D1Database, id: string, cutoff: number | null, uploadId: string | null,
): Promise<ItemRow | null> {
  return db.prepare(`UPDATE items SET cleanup_requested = 1, upload_id = COALESCE(?, upload_id)
                     WHERE id = ? AND status = 'pending'
                       AND (? IS NULL OR cleanup_requested = 1 OR created_at < ?)
                     RETURNING *`)
    .bind(uploadId, id, cutoff, cutoff)
    .first<ItemRow>()
}

export interface ListParams {
  limit: number
  cursor: { capturedAt: number; id: string } | null
  q: string | null
  kind: ItemKind | null
  favorite: boolean
}

/** Escape LIKE wildcards so user input matches literally (paired with ESCAPE '\'). */
export function escapeLike(input: string): string {
  return input.replace(/[\\%_]/g, (c) => `\\${c}`)
}

export async function listReady(db: D1Database, p: ListParams): Promise<ItemRow[]> {
  const where: string[] = [`status = 'ready'`]
  const binds: (string | number)[] = []
  if (p.cursor) {
    where.push(`(captured_at, id) < (?, ?)`)
    binds.push(p.cursor.capturedAt, p.cursor.id)
  }
  if (p.q) {
    where.push(`(title LIKE '%' || ? || '%' ESCAPE '\\' OR filename LIKE '%' || ? || '%' ESCAPE '\\')`)
    const escaped = escapeLike(p.q)
    binds.push(escaped, escaped)
  }
  if (p.kind) {
    where.push(`kind = ?`)
    binds.push(p.kind)
  }
  if (p.favorite) where.push(`favorite = 1`)
  binds.push(p.limit)
  const sql = `SELECT * FROM items WHERE ${where.join(' AND ')} ORDER BY captured_at DESC, id DESC LIMIT ?`
  const r = await db
    .prepare(sql)
    .bind(...binds)
    .all<ItemRow>()
  return r.results
}

export async function updateItem(
  db: D1Database,
  id: string,
  patch: { title?: string; favorite?: boolean },
): Promise<boolean> {
  const sets: string[] = []
  const binds: (string | number)[] = []
  if (patch.title !== undefined) {
    sets.push('title = ?')
    binds.push(patch.title)
  }
  if (patch.favorite !== undefined) {
    sets.push('favorite = ?')
    binds.push(patch.favorite ? 1 : 0)
  }
  if (sets.length === 0) return true
  binds.push(id)
  const r = await db
    .prepare(`UPDATE items SET ${sets.join(', ')} WHERE id = ? AND status = 'ready'`)
    .bind(...binds)
    .run()
  return (r.meta.changes ?? 0) > 0
}

/** Hide the row and its shares and durably queue storage cleanup in one transaction. */
export async function retireItem(db: D1Database, row: ItemRow, recheckAt: number): Promise<void> {
  const keys = [row.object_key, row.thumb_key ?? thumbObjectKey(row.id)]
  const predicate = `id = ? AND status = ?`
  await db.batch([
    ...keys.map((key) => db.prepare(
      `INSERT INTO storage_cleanup (object_key, due_at)
       SELECT ?, ? FROM items WHERE ${predicate}
       ON CONFLICT(object_key) DO NOTHING`,
    ).bind(key, recheckAt, row.id, row.status)),
    db.prepare(`DELETE FROM shares WHERE item_id IN (SELECT id FROM items WHERE ${predicate})`).bind(row.id, row.status),
    db.prepare(`DELETE FROM items WHERE ${predicate}`).bind(row.id, row.status),
  ])
}

export async function listCleanupCandidates(db: D1Database, cutoffMs: number, limit: number): Promise<ItemRow[]> {
  const r = await db
    .prepare(`SELECT * FROM items WHERE status = 'pending' AND (cleanup_requested = 1 OR created_at < ?)
              ORDER BY created_at LIMIT ?`)
    .bind(cutoffMs, limit)
    .all<ItemRow>()
  return r.results
}
