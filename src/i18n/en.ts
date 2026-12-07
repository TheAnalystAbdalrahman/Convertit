/**
 * The English messages: the source every other language translates, and what is shown when a
 * translation lacks a message. `{name}` is filled in by `t`. A message with plural forms lists
 * them by `Intl.PluralRules` category, with `other` always present; `{count}` is the number.
 */
export const en = {
  history: {
    title: 'Recent conversions',
    empty: 'No conversions yet.',
    retry: 'Retry',
    retryNamed: 'Retry {name}',
    progress: 'Conversion progress for {name}',
    cancel: 'Cancel',
    cancelling: 'Cancelling…',
    clearFinished: 'Clear finished',
    clearHint: 'Clearing the list does not touch any files.',
    readFailed: 'The job history could not be read.',
    startFailed: 'The conversion could not start.',
    cancelFailed: 'The conversion could not be cancelled.',
    clearFailed: 'The job history could not be cleared.',
    state: {
      queued: 'Waiting',
      running: 'Converting',
      succeeded: 'Converted',
      failed: 'Failed',
      cancelled: 'Cancelled',
      interrupted: 'Interrupted',
    },
    merged: 'Merged',
    saved: 'Saved',
    mergeWith: {
      one: 'Merge with {count} more file',
      other: 'Merge with {count} more files',
    },
    outcomeTo: '{state} to {file}',
    line: '{preset} · {outcome}',
    lineWithMessage: '{preset} · {outcome}. {message}',
  },
} as const;
