/* SPDX-License-Identifier: MIT */
#ifndef NV_RS_GR_RESET_TICKET_H
#define NV_RS_GR_RESET_TICKET_H
/*
 * GR reset requests of one GPU's runtime worker, counted as tickets (#500).
 *
 * A requester takes the next ticket and raises the worker's request flag. The worker clears
 * the flag and takes every ticket handed out so far before it starts a reset, so requests
 * that arrive before it looks are served by one reset. When that reset completes, every ticket
 * it took is done. A GR reset is in flight while a ticket is handed out and not done.
 *
 * A request can land after the flag is cleared and before the take. That reset covers it, but
 * its flag stays set. The next take then sees a ticket already completed (done >= taken).
 * Starting another reset would run with done == requested, so busy would read false. Skip it.
 *
 * A single "busy" flag set at request and cleared at completion was not enough: a requester
 * that timed out leaves the worker running, a second request then sets the flag and queues,
 * and the first completion clears the flag (and woke the second requester) while the second
 * reset is still to run. A CE map pass of that GPU, which checks the flag under the RM API
 * node lock, could then overlap the second reset.
 *
 * Requesters are serialized by the RM API node lock; the worker is the only one to take and
 * complete. Tickets never wrap (64 bits). A request whose worker stops before taking it stays
 * in flight until the runtime starts again and the tickets are reset, as before.
 */
#ifdef NV_RS_GR_RESET_TICKET_HOST_FIXTURE
#include <stdbool.h>
#include <stdint.h>
typedef uint64_t u64;
#define nv_rs_ticket_load(p) __atomic_load_n((p), __ATOMIC_ACQUIRE)
#define nv_rs_ticket_store(p, v) __atomic_store_n((p), (v), __ATOMIC_RELEASE)
#define nv_rs_ticket_full_barrier() __atomic_thread_fence(__ATOMIC_SEQ_CST)
#else
#include <linux/types.h>
#include <asm/barrier.h>
#define nv_rs_ticket_load(p) smp_load_acquire(p)
#define nv_rs_ticket_store(p, v) smp_store_release((p), (v))
#define nv_rs_ticket_full_barrier() smp_mb()
#endif

struct nv_rs_gr_reset_tickets {
    u64 requested; /* last ticket handed out */
    u64 taken;     /* worker only: the newest ticket the reset it is running covers */
    u64 done;      /* the newest ticket a completed reset covers */
};

/* Nothing requested, nothing in flight. Only while no requester or worker can run. */
static inline void nv_rs_gr_reset_tickets_init(struct nv_rs_gr_reset_tickets *t)
{
    t->requested = 0;
    t->taken = 0;
    t->done = 0;
}

/* Requester, before it raises the worker's request flag (with release ordering). */
static inline u64 nv_rs_gr_reset_ticket_request(struct nv_rs_gr_reset_tickets *t)
{
    u64 ticket = t->requested + 1;
    nv_rs_ticket_store(&t->requested, ticket);
    return ticket;
}

/* Worker, after it cleared the request flag and before the reset: the reset covers every
 * ticket handed out by now. A request that raises the flag after this is served by the next
 * reset, unless its ticket was already in this snapshot (then skip: taken already done). */
static inline void nv_rs_gr_reset_ticket_take(struct nv_rs_gr_reset_tickets *t)
{
    nv_rs_ticket_full_barrier();
    t->taken = nv_rs_ticket_load(&t->requested);
}

/* Worker, after take: this snapshot is already completed, so a leftover request flag must
 * not start another reset. A genuinely newer ticket has taken > done and still resets. */
static inline bool nv_rs_gr_reset_taken_already_done(struct nv_rs_gr_reset_tickets *t)
{
    return nv_rs_ticket_load(&t->done) >= t->taken;
}

/* Worker, once the reset it took tickets for has finished (whatever its result). */
static inline void nv_rs_gr_reset_ticket_complete(struct nv_rs_gr_reset_tickets *t)
{
    nv_rs_ticket_store(&t->done, t->taken);
}

/* Whether a reset has been requested and not yet completed. */
static inline bool nv_rs_gr_reset_in_flight(struct nv_rs_gr_reset_tickets *t)
{
    return nv_rs_ticket_load(&t->done) != nv_rs_ticket_load(&t->requested);
}

/* Whether a reset that started after `ticket` was handed out has completed. */
static inline bool nv_rs_gr_reset_ticket_done(struct nv_rs_gr_reset_tickets *t, u64 ticket)
{
    return nv_rs_ticket_load(&t->done) >= ticket;
}
#endif
