/* Must not pass: the URL is shorter than its length says. */
#include "webtransport.h"

wt_status open(wt_engine engine, wt_cq queue);
wt_status open(wt_engine engine, wt_cq queue) {
    const uint8_t url[4] = {'h', 't', 't', 'p'};
    return wt_client_connect(engine, queue, url, 40, NULL, 0, NULL, NULL);
}
