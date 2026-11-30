---
name: replay-payment
description: Review a checkout dependency promotion against saved environment replay evidence.
---
Read the release nodes in AllSource. Follow each release's verified_by links. Compare
staging and production by build digest before reporting a promotion. One order must
produce one charge even when a receipt is lost and the client retries. If either
check is missing, report unknown. Cite the commit, gate record and serving version.
The example's release worker alone writes the local production pointer.
