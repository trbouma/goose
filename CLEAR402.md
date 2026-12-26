# Clear402 discovery in this Goose fork

Phase 1 lets you inspect advertised model prices without buying an answer.
Use the binary built from this branch. An existing Goose installation
does not include these commands.

```sh
goose clear402-rates
goose clear402-rates --json
```

The command explicitly requests the public catalog. It does not require
provider registration. To include Clear402 in Goose's provider registry
and enable model inventory discovery for one process, launch that process
with `GOOSE_CLEAR402_DISCOVERY=1`. Leave the variable unset for normal use.
Keep your current provider selected for coding. Clear402 refuses inference,
including Goose's normal provider test prompt.

## Reading an offer

A model may have several prices in different credits. The inventory lists
each model once. The command shows a row for each offer. Prices are per
call. The maximum tender is the largest token value advertised for payment
with change. A listed fee cap is separate from the base price.

The JSON output includes the full model ID, route, mint, unit, keyset
and any advertised Lightning price. A missing route ID means the offer
uses the mint and unit selector. A friendly credit name alone cannot
identify a balance. These prices are for comparison only. They do not
authorize spending or establish tool support.

## Network boundary

The adapter only reads [the model catalog](https://compute.safebox.dev/v1/models).
It rejects redirects and responses larger than 1 MiB. It requires no API
key, reads no wallet and never contacts a mint or inference backend.
The catalog may change between requests. Goose's dollar-per-token
pricing fields are not used to display credit prices.

[Clear402 model discovery](https://trbouma.github.io/clear402/api-reference/models/)
· [Funded Software Development](https://trbouma.github.io/clear402/milestone-018/)
