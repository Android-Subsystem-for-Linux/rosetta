//go:build !rosetta_mobile_assets

package assets

import _ "embed"

//go:embed mnt.erofs
var packagedImage []byte
