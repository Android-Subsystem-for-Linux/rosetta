//go:build !asl_mobile_assets

package assets

import _ "embed"

//go:embed core.erofs
var packagedImage []byte
