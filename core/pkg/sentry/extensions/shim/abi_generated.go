// Code generated from shim/abi/execution.rs by xta64-bindings; DO NOT EDIT.

//go:generate cargo run --quiet --locked --manifest-path ../../../../../shim/tools/xta64-bindings/Cargo.toml -- go abi_generated.go

package shim

const (
	PrepareExecution  = 1074811648
	ConfigSize        = 16
	ConfigISA         = 0
	ConfigNaNMode     = 4
	ConfigRoundMode   = 6
	ConfigBridgeCache = 8
	BridgeCacheSize   = 98304
	ISAX64            = 1
	NaNModes          = 2
	RoundModes        = 3
	ImageSize         = 4096
	ImageConfig       = 2048
	ResourceImage     = 1
)
