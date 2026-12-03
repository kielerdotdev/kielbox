import { z } from 'zod'
import { KINDS } from './format'
import { decodeShareToken, ULID_RE } from './ids'

export const MAX_TITLE_LENGTH = 300
export const MAX_SEARCH_LENGTH = 200
export const MAX_COMPLETION_PARTS = 10_000
export const MAX_ETAG_LENGTH = 200
export const SHARE_REQUEST_CANNOT_BE_REUSED = 'this share request cannot be reused'
const noControl = (s: string) => !/[\u0000-\u001f\u007f]/.test(s)
const byteLength = (s: string) => new TextEncoder().encode(s).length
export const captureTitleSchema = z.string().trim().min(1).max(MAX_TITLE_LENGTH).refine(noControl, 'title must not contain control characters')
const kind = z.enum(KINDS)
const q = z.string().trim().max(MAX_SEARCH_LENGTH)
const limit = z.number().int().min(1).max(100)
const cursor = z.string().max(200)
export const itemIdSchema = z.object({ id: z.string().regex(ULID_RE, 'item not found') })

export const librarySearchSchema = z.object({
  q: q.optional().catch(undefined),
  kind: kind.optional().catch(undefined),
  favorite: z.boolean().optional().catch(undefined),
  cursor: cursor.optional().catch(undefined),
})

export const listItemsSchema = z.object({
  q: q.optional(),
  kind: kind.optional(),
  favorite: z.boolean().optional(),
  cursor: cursor.optional(),
  limit: limit.optional(),
})

export const createUploadSchema = z.object({
  filename: z
    .string()
    .min(1)
    .refine((s) => byteLength(s) <= 255, 'filename must be at most 255 bytes')
    .refine(noControl, 'filename must not contain control characters'),
  size: z.number().int().min(1),
  content_type: z.string().min(1).max(100),
  kind,
  title: captureTitleSchema.optional(),
  captured_at: z.number().int().min(0).max(8.64e15),
  width: z.number().int().min(1).max(100_000).optional(),
  height: z.number().int().min(1).max(100_000).optional(),
  duration_ms: z.number().int().min(0).max(31_536_000_000).optional(),
  thumbnail: z.boolean().optional(),
})
export type CreateUploadInput = z.infer<typeof createUploadSchema>

export const partsRequestSchema = z.object({
  part_numbers: z.array(z.number().int().min(1).max(MAX_COMPLETION_PARTS)).min(1).max(32),
})

export const completeSchema = z.object({
  parts: z
    .array(z.object({
      part_number: z.number().int().min(1).max(MAX_COMPLETION_PARTS),
      etag: z.string().min(1).max(MAX_ETAG_LENGTH).refine(noControl, 'etag must not contain control characters'),
    }))
    .max(MAX_COMPLETION_PARTS)
    .optional(),
})

export const listQuerySchema = z.object({
  limit: z.coerce.number().pipe(limit).default(50),
  cursor: cursor.optional(),
  q: q.optional(),
  kind: kind.optional(),
  favorite: z.enum(['1', 'true']).optional(),
})

const patch = { title: captureTitleSchema.optional(), favorite: z.boolean().optional() }
const hasPatch = (v: { title?: string; favorite?: boolean }) => v.title !== undefined || v.favorite !== undefined
export const patchItemSchema = z.object(patch).refine(hasPatch, 'nothing to update')
export const updateItemSchema = itemIdSchema.extend(patch).refine(hasPatch, 'nothing to update')

export const createShareSchema = z.object({
  expires_in_seconds: z
    .number()
    .int()
    .min(60)
    .max(10 * 365 * 86_400)
    .nullable()
    .optional(),
  allow_download: z.boolean().optional(),
  request_token: z.string().length(43).refine((v) => decodeShareToken(v) !== null, 'invalid share request token').optional(),
})
export const createShareWithItemSchema = itemIdSchema.extend(createShareSchema.shape)
export type CreateShareInput = z.infer<typeof createShareSchema>
export const shareHistorySchema = itemIdSchema.extend({ cursor: cursor.optional() })
