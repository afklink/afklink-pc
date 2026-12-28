/**
 * Answers in order: each `next()` is a new turn and says, whenever asked, whether it is still the
 * last one — a slow answer to an earlier press or read is dropped.
 */
export function turns(): { next: () => () => boolean } {
  let last = 0;
  return {
    next: () => {
      const mine = ++last;
      return () => mine === last;
    },
  };
}
