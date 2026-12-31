package main

import (
	"cmp"
	"fmt"
	"go/types"
	"slices"
	"strings"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

func (a *analyzer) buildRecord(
	pkgPath, name string,
	meta *declMeta,
	st *types.Struct,
	ann *pkgAnnotations,
) (*irpb.Record, error) {
	rec := &irpb.Record{
		GoName: name,
		Doc:    meta.doc,
		Fields: make([]*irpb.Field, 0, st.NumFields()),
	}
	seenKotlinFields := map[string]bool{}
	for i := range st.NumFields() {
		f := st.Field(i)
		if !f.Exported() {
			return nil, fmt.Errorf("record %s.%s has unexported field %q (all fields of //gobind:record must be exported)", pkgPath, name, f.Name())
		}
		if f.Embedded() {
			return nil, fmt.Errorf("record %s.%s has embedded field %q (not supported on //gobind:record)", pkgPath, name, f.Name())
		}
		ref, err := a.resolveTypeRef(fmt.Sprintf("record %s.%s field %s", pkgPath, name, f.Name()), f.Type())
		if err != nil {
			return nil, err
		}
		switch ref.Kind.(type) {
		case *irpb.TypeRef_Primitive, *irpb.TypeRef_Record, *irpb.TypeRef_Slice:
		default:
			return nil, fmt.Errorf("record %s.%s field %s must be a primitive, //gobind:record, or slice", pkgPath, name, f.Name())
		}
		ktName := goToKotlinIdent(f.Name())
		if strings.HasPrefix(ktName, "__gobind_") {
			return nil, fmt.Errorf("record %s.%s field %q collides with reserved gobind prefix \"__gobind_\"", pkgPath, name, f.Name())
		}
		if seenKotlinFields[ktName] {
			return nil, fmt.Errorf("record %s.%s has duplicate Kotlin field name %q (from Go field %q)", pkgPath, name, ktName, f.Name())
		}
		seenKotlinFields[ktName] = true
		rec.Fields = append(rec.Fields, &irpb.Field{
			GoName:     f.Name(),
			KotlinName: ktName,
			Doc:        ann.fieldDocs[methodKey{recvType: name, method: f.Name()}],
			Type:       ref,
		})
	}
	return rec, nil
}

func (a *analyzer) buildHandle(
	pkgPath, name string,
	meta *declMeta,
	named *types.Named,
	ann *pkgAnnotations,
) (*irpb.Handle, error) {
	var methods []*types.Func
	for i := range named.NumMethods() {
		m := named.Method(i)
		if m.Exported() {
			methods = append(methods, m)
		}
	}
	slices.SortFunc(methods, func(x, y *types.Func) int {
		return cmp.Compare(x.Name(), y.Name())
	})

	handle := &irpb.Handle{
		GoName:  name,
		Doc:     meta.doc,
		Methods: make([]*irpb.Function, 0, len(methods)),
	}
	for _, m := range methods {
		var doc string
		var bufDirs bufferDirectives
		if mm, ok := ann.methods[methodKey{recvType: name, method: m.Name()}]; ok {
			doc = mm.doc
			bufDirs = mm.bufferDirectives
		}
		sig := m.Type().(*types.Signature)
		fn, err := a.buildFunction(fmt.Sprintf("%s.%s.%s", pkgPath, name, m.Name()), m.Name(), doc, sig, bufDirs, true)
		if err != nil {
			return nil, err
		}
		handle.Methods = append(handle.Methods, fn)
	}
	return handle, nil
}

func (a *analyzer) buildInterface(
	pkgPath, name string,
	meta *declMeta,
	iface *types.Interface,
	ann *pkgAnnotations,
) (*irpb.Interface, error) {
	irIface := &irpb.Interface{
		GoName: name,
		Doc:    meta.doc,
	}

	for i := range iface.NumEmbeddeds() {
		emb := iface.EmbeddedType(i)
		named, ok := emb.(*types.Named)
		if !ok || named.Obj().Pkg() == nil {
			return nil, fmt.Errorf("interface %s.%s embeds unsupported type %s", pkgPath, name, emb)
		}
		key := typeKey{importPath: named.Obj().Pkg().Path(), name: named.Obj().Name()}
		if a.typeKinds[key] != kindExport {
			return nil, fmt.Errorf(
				"interface %s.%s embeds %s.%s which is not annotated with //gobind:export in bound deps",
				pkgPath, name, key.importPath, key.name,
			)
		}
		irIface.Embedded = append(irIface.Embedded, &irpb.TypeName{
			GoImportPath: key.importPath,
			GoName:       key.name,
		})
	}
	slices.SortFunc(irIface.Embedded, func(x, y *irpb.TypeName) int {
		if c := cmp.Compare(x.GoImportPath, y.GoImportPath); c != 0 {
			return c
		}
		return cmp.Compare(x.GoName, y.GoName)
	})

	var methods []*types.Func
	for i := range iface.NumExplicitMethods() {
		m := iface.ExplicitMethod(i)
		if !m.Exported() {
			return nil, fmt.Errorf("interface %s.%s has unexported method %s", pkgPath, name, m.Name())
		}
		methods = append(methods, m)
	}
	slices.SortFunc(methods, func(x, y *types.Func) int {
		return cmp.Compare(x.Name(), y.Name())
	})

	irIface.Methods = make([]*irpb.Function, 0, len(methods))
	for _, m := range methods {
		doc := ann.ifaceDocs[methodKey{recvType: name, method: m.Name()}]
		sig := m.Type().(*types.Signature)
		fn, err := a.buildFunction(fmt.Sprintf("%s.%s.%s", pkgPath, name, m.Name()), m.Name(), doc, sig, bufferDirectives{}, false)
		if err != nil {
			return nil, err
		}
		irIface.Methods = append(irIface.Methods, fn)
	}
	return irIface, nil
}

func (a *analyzer) buildFunction(
	desc, goName, doc string,
	sig *types.Signature,
	bufDirs bufferDirectives,
	allowBufDirs bool,
) (*irpb.Function, error) {
	if sig.TypeParams().Len() > 0 {
		return nil, fmt.Errorf("%s: generic functions are not supported by gobind", desc)
	}
	if sig.Variadic() {
		return nil, fmt.Errorf("%s: variadic functions are not supported by gobind", desc)
	}

	params := sig.Params()
	startIdx := 0
	hasContext := false
	if params.Len() > 0 && isContextType(params.At(0).Type()) {
		hasContext = true
		startIdx = 1
	}

	directSet, ownedSet, err := validateBufferDirectives(desc, bufDirs, allowBufDirs, hasContext)
	if err != nil {
		return nil, err
	}
	irParams, err := a.buildFunctionParams(desc, params, startIdx, bufDirs, directSet, ownedSet)
	if err != nil {
		return nil, err
	}
	retType, returnsErr, err := a.buildFunctionResult(desc, sig.Results(), hasContext, bufDirs.ownedReturn)
	if err != nil {
		return nil, err
	}

	return &irpb.Function{
		GoName:            goName,
		KotlinName:        goToKotlinIdent(goName),
		Doc:               doc,
		HasContext:        hasContext,
		ReturnsError:      returnsErr,
		Params:            irParams,
		ReturnType:        retType,
		ReturnOwnedBuffer: bufDirs.ownedReturn,
	}, nil
}

func validateBufferDirectives(
	desc string,
	bufDirs bufferDirectives,
	allowBufDirs, hasContext bool,
) (directSet, ownedSet map[string]bool, err error) {
	if !allowBufDirs && !bufDirs.empty() {
		return nil, nil, fmt.Errorf("%s: %s is not allowed on interface methods", desc, bufDirs.firstDirective())
	}
	directSet = make(map[string]bool, len(bufDirs.directParams))
	for _, p := range bufDirs.directParams {
		if hasContext {
			return nil, nil, fmt.Errorf("%s: //gobind:direct is forbidden on context.Context async function (param %q)", desc, p)
		}
		if directSet[p] {
			return nil, nil, fmt.Errorf("%s: duplicate //gobind:direct for param %q", desc, p)
		}
		directSet[p] = true
	}
	ownedSet = make(map[string]bool, len(bufDirs.ownedParams))
	for _, p := range bufDirs.ownedParams {
		if ownedSet[p] {
			return nil, nil, fmt.Errorf("%s: duplicate //gobind:owned for param %q", desc, p)
		}
		if directSet[p] {
			return nil, nil, fmt.Errorf("%s: parameter %q cannot have both //gobind:direct and //gobind:owned", desc, p)
		}
		ownedSet[p] = true
	}
	return directSet, ownedSet, nil
}

func (a *analyzer) buildFunctionParams(
	desc string,
	params *types.Tuple,
	startIdx int,
	bufDirs bufferDirectives,
	directSet, ownedSet map[string]bool,
) ([]*irpb.Param, error) {
	out := make([]*irpb.Param, 0, params.Len()-startIdx)
	usedDirect := make(map[string]bool, len(directSet))
	usedOwned := make(map[string]bool, len(ownedSet))
	seenKotlinParams := map[string]bool{}
	for i := startIdx; i < params.Len(); i++ {
		p := params.At(i)
		if isContextType(p.Type()) {
			return nil, fmt.Errorf("%s: context.Context is only supported as the first parameter", desc)
		}
		ref, err := a.resolveTypeRef(fmt.Sprintf("%s param %d (%s)", desc, i, p.Name()), p.Type())
		if err != nil {
			return nil, err
		}
		pGoName := goParamName(p.Name(), i-startIdx)
		pKtName := goToKotlinIdent(pGoName)
		if strings.HasPrefix(pKtName, "__gobind_") {
			return nil, fmt.Errorf("%s: parameter %q collides with reserved gobind prefix \"__gobind_\"", desc, pGoName)
		}
		if seenKotlinParams[pKtName] {
			return nil, fmt.Errorf("%s: duplicate Kotlin parameter name %q (from Go param %d %q)", desc, pKtName, i, p.Name())
		}
		seenKotlinParams[pKtName] = true
		isDirect := directSet[p.Name()]
		isOwned := ownedSet[p.Name()]
		if isDirect || isOwned {
			if !isPrimitive(ref, irpb.Primitive_BYTES) {
				dir := "//gobind:direct"
				if isOwned {
					dir = "//gobind:owned"
				}
				return nil, fmt.Errorf("%s: %s param %q must have type []byte", desc, dir, p.Name())
			}
			if isDirect {
				usedDirect[p.Name()] = true
			} else {
				usedOwned[p.Name()] = true
			}
		}
		out = append(out, &irpb.Param{
			GoName:       pGoName,
			KotlinName:   pKtName,
			Type:         ref,
			DirectBuffer: isDirect,
			OwnedBuffer:  isOwned,
		})
	}
	for _, p := range bufDirs.directParams {
		if !usedDirect[p] {
			return nil, fmt.Errorf("%s: //gobind:direct references unknown parameter %q", desc, p)
		}
	}
	for _, p := range bufDirs.ownedParams {
		if !usedOwned[p] {
			return nil, fmt.Errorf("%s: //gobind:owned references unknown parameter %q", desc, p)
		}
	}
	return out, nil
}

func (a *analyzer) buildFunctionResult(
	desc string,
	results *types.Tuple,
	hasContext, ownedReturn bool,
) (*irpb.TypeRef, bool, error) {
	var retType *irpb.TypeRef
	var returnsErr bool
	switch results.Len() {
	case 0:
	case 1:
		r0 := results.At(0).Type()
		if isErrorType(r0) {
			returnsErr = true
		} else {
			ref, err := a.resolveTypeRef(desc+" return value", r0)
			if err != nil {
				return nil, false, err
			}
			retType = ref
		}
	case 2:
		r0 := results.At(0).Type()
		r1 := results.At(1).Type()
		if !isErrorType(r1) {
			return nil, false, fmt.Errorf("%s: second return value must be error, got %s", desc, r1)
		}
		if isErrorType(r0) {
			return nil, false, fmt.Errorf("%s: first return value cannot be error", desc)
		}
		ref, err := a.resolveTypeRef(desc+" return value", r0)
		if err != nil {
			return nil, false, err
		}
		retType = ref
		returnsErr = true
	default:
		return nil, false, fmt.Errorf("%s: at most 2 return values (T, error) are supported, got %d", desc, results.Len())
	}

	if hasContext && !returnsErr {
		return nil, false, fmt.Errorf("%s: context.Context function must return error to propagate cancellation", desc)
	}
	if ownedReturn && (retType == nil || !isPrimitive(retType, irpb.Primitive_BYTES)) {
		return nil, false, fmt.Errorf("%s: //gobind:owned return requires a []byte return value", desc)
	}
	return retType, returnsErr, nil
}

func (a *analyzer) resolveTypeRef(desc string, t types.Type) (*irpb.TypeRef, error) {
	if isByteSlice(t) {
		return &irpb.TypeRef{Kind: &irpb.TypeRef_Primitive{Primitive: irpb.Primitive_BYTES}}, nil
	}
	if sl, ok := t.(*types.Slice); ok {
		elemRef, err := a.resolveTypeRef(desc+" element", sl.Elem())
		if err != nil {
			return nil, err
		}
		switch elemRef.Kind.(type) {
		case *irpb.TypeRef_Primitive, *irpb.TypeRef_Record, *irpb.TypeRef_Slice:
			return &irpb.TypeRef{Kind: &irpb.TypeRef_Slice{Slice: elemRef}}, nil
		default:
			return nil, fmt.Errorf("%s: slice element must be a primitive, //gobind:record, or slice", desc)
		}
	}
	if basic, ok := t.(*types.Basic); ok {
		prim, ok := basicToPrimitive(basic.Kind())
		if !ok {
			return nil, fmt.Errorf("%s: unsupported basic type %s (use explicit fixed-width types like int32/int64)", desc, t)
		}
		return &irpb.TypeRef{Kind: &irpb.TypeRef_Primitive{Primitive: prim}}, nil
	}
	if ptr, ok := t.(*types.Pointer); ok {
		named, ok := ptr.Elem().(*types.Named)
		if !ok || named.Obj().Pkg() == nil {
			return nil, fmt.Errorf("%s: unsupported pointer type %s", desc, t)
		}
		key := typeKey{importPath: named.Obj().Pkg().Path(), name: named.Obj().Name()}
		kind := a.typeKinds[key]
		if kind == kindObject {
			return &irpb.TypeRef{
				Kind: &irpb.TypeRef_Handle{
					Handle: &irpb.TypeName{GoImportPath: key.importPath, GoName: key.name},
				},
			}, nil
		}
		if kind == kindRecord {
			return nil, fmt.Errorf("%s: //gobind:record %s.%s must be passed by value, not pointer", desc, key.importPath, key.name)
		}
		return nil, fmt.Errorf("%s: pointer type *%s.%s is not annotated with //gobind:object in bound deps", desc, key.importPath, key.name)
	}
	if named, ok := t.(*types.Named); ok && named.Obj().Pkg() != nil {
		key := typeKey{importPath: named.Obj().Pkg().Path(), name: named.Obj().Name()}
		switch a.typeKinds[key] {
		case kindRecord:
			return &irpb.TypeRef{
				Kind: &irpb.TypeRef_Record{
					Record: &irpb.TypeName{GoImportPath: key.importPath, GoName: key.name},
				},
			}, nil
		case kindExport:
			return &irpb.TypeRef{
				Kind: &irpb.TypeRef_Iface{
					Iface: &irpb.TypeName{GoImportPath: key.importPath, GoName: key.name},
				},
			}, nil
		case kindObject:
			return nil, fmt.Errorf("%s: //gobind:object %s.%s must be passed as pointer *%s", desc, key.importPath, key.name, key.name)
		default:
			return nil, fmt.Errorf("%s: type %s.%s is not annotated with //gobind:{export,object,record} in bound deps", desc, key.importPath, key.name)
		}
	}
	return nil, fmt.Errorf("%s: unsupported type %s", desc, t)
}

func isContextType(t types.Type) bool {
	named, ok := t.(*types.Named)
	return ok && named.Obj().Pkg() != nil && named.Obj().Pkg().Path() == "context" && named.Obj().Name() == "Context"
}

func isErrorType(t types.Type) bool {
	named, ok := t.(*types.Named)
	return ok && named.Obj().Pkg() == nil && named.Obj().Name() == "error"
}

func isByteSlice(t types.Type) bool {
	sl, ok := t.(*types.Slice)
	if !ok {
		return false
	}
	basic, ok := sl.Elem().(*types.Basic)
	return ok && basic.Kind() == types.Byte
}

func basicToPrimitive(kind types.BasicKind) (irpb.Primitive, bool) {
	switch kind {
	case types.Bool:
		return irpb.Primitive_BOOL, true
	case types.Int32:
		return irpb.Primitive_INT32, true
	case types.Int64:
		return irpb.Primitive_INT64, true
	case types.Uint32:
		return irpb.Primitive_UINT32, true
	case types.Uint64:
		return irpb.Primitive_UINT64, true
	case types.Float32:
		return irpb.Primitive_FLOAT32, true
	case types.Float64:
		return irpb.Primitive_FLOAT64, true
	case types.String:
		return irpb.Primitive_STRING, true
	default:
		return irpb.Primitive_PRIMITIVE_UNSPECIFIED, false
	}
}

func sortedKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	return keys
}
