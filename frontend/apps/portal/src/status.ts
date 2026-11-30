import type { BadgeVariants } from '@stemic/ui'

/** Badge colours for message, payment and approval statuses. */
export function statusVariant(status: string): BadgeVariants['variant'] {
  switch (status) {
    case 'sent':
    case 'delivered':
    case 'completed':
    case 'succeeded':
    case 'active':
    case 'approved':
    case 'verified':
      return 'success'
    case 'failed':
    case 'undelivered':
    case 'bounced':
    case 'complained':
    case 'rejected':
    case 'cancelled':
      return 'destructive'
    case 'queued':
    case 'sending':
    case 'pending':
    case 'pending_approval':
    case 'needs_review':
    case 'unknown':
      return 'warning'
    default:
      return 'secondary'
  }
}
