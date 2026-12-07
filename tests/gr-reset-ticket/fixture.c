// SPDX-License-Identifier: MIT
/* Host fixture for kernel-open/nvidia/gr_reset_ticket.h: the GR reset in-flight state a CE map
 * pass checks (nv_rs_runtime_gr_reset_busy) across overlapping requests (#500). Each step
 * mirrors what gpu_owner.c does: a request takes a ticket and raises the flag; the worker's
 * park wait clears the flag and takes; the reset completes. */
#include <assert.h>
#include <stdio.h>

#define NV_RS_GR_RESET_TICKET_HOST_FIXTURE 1
#include "gr_reset_ticket.h"

struct owner {
    struct nv_rs_gr_reset_tickets t;
    bool req;
};

static u64 request(struct owner *o)
{
    u64 ticket = nv_rs_gr_reset_ticket_request(&o->t);
    o->req = true;
    return ticket;
}

/* The worker's park wait: returns whether it starts a reset. */
static bool worker_takes(struct owner *o)
{
    if (!o->req)
        return false;
    o->req = false;
    nv_rs_gr_reset_ticket_take(&o->t);
    if (nv_rs_gr_reset_taken_already_done(&o->t))
        return false;
    return true;
}

static void worker_completes(struct owner *o)
{
    nv_rs_gr_reset_ticket_complete(&o->t);
}

/* CodeRabbit's case: request 1 times out while its reset runs, request 2 queues, reset 1
 * completes. A CE pass must still see a reset in flight, and requester 2 must not be woken. */
static void timed_out_request_then_a_second_one(void)
{
    struct owner o = { 0 };
    u64 first, second;
    assert(!nv_rs_gr_reset_in_flight(&o.t));
    first = request(&o);
    assert(nv_rs_gr_reset_in_flight(&o.t));
    assert(worker_takes(&o));
    /* Requester 1 gives up after 5 s; the worker is still in reset 1. */
    second = request(&o);
    assert(second > first);
    assert(nv_rs_gr_reset_in_flight(&o.t));
    worker_completes(&o); /* reset 1 */
    assert(nv_rs_gr_reset_ticket_done(&o.t, first));
    assert(!nv_rs_gr_reset_ticket_done(&o.t, second));
    assert(nv_rs_gr_reset_in_flight(&o.t)); /* the CE pass defers */
    assert(worker_takes(&o));               /* reset 2 */
    assert(nv_rs_gr_reset_in_flight(&o.t));
    worker_completes(&o);
    assert(nv_rs_gr_reset_ticket_done(&o.t, second));
    assert(!nv_rs_gr_reset_in_flight(&o.t)); /* now the CE pass runs */
    assert(!worker_takes(&o));
}

/* Two requests before the worker looks (the first timed out while the worker was busy
 * elsewhere): one reset serves both, and nothing stays in flight afterwards. */
static void requests_the_worker_had_not_seen_share_one_reset(void)
{
    struct owner o = { 0 };
    u64 first = request(&o);
    u64 second = request(&o);
    assert(worker_takes(&o));
    worker_completes(&o);
    assert(nv_rs_gr_reset_ticket_done(&o.t, first));
    assert(nv_rs_gr_reset_ticket_done(&o.t, second));
    assert(!nv_rs_gr_reset_in_flight(&o.t));
    assert(!worker_takes(&o));
}

/* A request made after the worker took its tickets is served by the next reset. */
static void request_after_the_take_waits_for_the_next_reset(void)
{
    struct owner o = { 0 };
    u64 first = request(&o), second;
    assert(worker_takes(&o));
    second = request(&o);
    worker_completes(&o);
    assert(nv_rs_gr_reset_ticket_done(&o.t, first));
    assert(!nv_rs_gr_reset_ticket_done(&o.t, second));
    assert(nv_rs_gr_reset_in_flight(&o.t));
    assert(worker_takes(&o));
    worker_completes(&o);
    assert(!nv_rs_gr_reset_in_flight(&o.t));
}

/* The worker stops with a request it never took: still in flight (nothing confirms the GPU
 * is out of the reset path) until the runtime starts again. */
static void request_pending_at_stop_stays_in_flight_until_restart(void)
{
    struct owner o = { 0 };
    (void)request(&o);
    assert(nv_rs_gr_reset_in_flight(&o.t));
    nv_rs_gr_reset_tickets_init(&o.t);
    o.req = false;
    assert(!nv_rs_gr_reset_in_flight(&o.t));
}

/* Request A times out; the worker clears the request flag, then request B publishes ticket 2
 * and sets the flag before the take. Reset 1 covers both. worker_takes() does not model this
 * gap: it clears and takes with no room for B in between. The leftover flag must not start a
 * second reset, because that reset would run with done == requested and busy would be false. */
static void request_between_flag_clear_and_take_does_not_start_a_second_reset(void)
{
    struct owner o = { 0 };
    u64 first, second;
    bool started;

    first = request(&o);
    assert(o.req);
    o.req = false; /* worker consumes the flag, has not taken tickets yet */
    second = request(&o); /* B in that window */
    assert(second > first);
    assert(o.req);
    nv_rs_gr_reset_ticket_take(&o.t);
    assert(nv_rs_gr_reset_in_flight(&o.t));
    worker_completes(&o); /* reset 1 completes ticket 2 */
    assert(nv_rs_gr_reset_ticket_done(&o.t, first));
    assert(nv_rs_gr_reset_ticket_done(&o.t, second));
    assert(!nv_rs_gr_reset_in_flight(&o.t));
    started = worker_takes(&o);
    /* Leftover flag. Starting another reset here would have done == requested. */
    assert(!started);
    assert(!nv_rs_gr_reset_in_flight(&o.t));
    assert(!o.req);
    /* A later request is still a new ticket and still starts a reset. */
    (void)request(&o);
    assert(worker_takes(&o));
    assert(nv_rs_gr_reset_in_flight(&o.t));
    worker_completes(&o);
    assert(!nv_rs_gr_reset_in_flight(&o.t));
}

int main(void)
{
    timed_out_request_then_a_second_one();
    requests_the_worker_had_not_seen_share_one_reset();
    request_after_the_take_waits_for_the_next_reset();
    request_pending_at_stop_stays_in_flight_until_restart();
    request_between_flag_clear_and_take_does_not_start_a_second_reset();
    puts("gr_reset_ticket fixture passed");
    return 0;
}
