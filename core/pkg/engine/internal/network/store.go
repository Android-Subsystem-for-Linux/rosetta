package network

import (
	"encoding/json"

	"github.com/moby/moby/v2/daemon/libnetwork/datastore"
)

// bridgePrefix is the store key of bridge networks, as in the Linux driver.
const bridgePrefix = "bridge"

func (c *networkConfig) Key() []string { return []string{bridgePrefix, c.ID} }

func (c *networkConfig) KeyPrefix() []string { return []string{bridgePrefix} }

func (c *networkConfig) Value() []byte {
	value, err := json.Marshal(c)
	if err != nil {
		return nil
	}
	return value
}

func (c *networkConfig) SetValue(value []byte) error { return json.Unmarshal(value, c) }

func (c *networkConfig) Index() uint64 { return c.dbIndex }

func (c *networkConfig) SetIndex(index uint64) {
	c.dbIndex = index
	c.dbExists = true
}

func (c *networkConfig) Exists() bool { return c.dbExists }

func (c *networkConfig) Skip() bool { return false }

func (c *networkConfig) New() datastore.KVObject { return &networkConfig{} }

func (c *networkConfig) CopyTo(o datastore.KVObject) error {
	*o.(*networkConfig) = *c
	return nil
}
