//go:build android && arm64 && cgo

package bind

// The binding includes the container engine's package; importing it keeps the
// engine module in the build list that gomobile resolves it from.
import _ "github.com/LukeXeon/rosetta/engine"
