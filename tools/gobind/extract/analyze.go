package main

import (
	"cmp"
	"fmt"
	"go/ast"
	"go/token"
	"go/types"
	"slices"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
	"google.golang.org/protobuf/proto"
)

type analyzeConfig struct {
	libName        string
	kotlinPackage  string
	runtimePackage string
}

type packageInput struct {
	pkg   *types.Package
	files []*ast.File
}

type typeKey struct {
	importPath string
	name       string
}

type analyzer struct {
	fset      *token.FileSet
	cfg       analyzeConfig
	inputs    []packageInput
	anns      map[string]*pkgAnnotations
	typeKinds map[typeKey]symbolKind
	ifaces    map[typeKey]*irpb.Interface
	records   map[typeKey]*irpb.Record
}

func analyzeModule(fset *token.FileSet, cfg analyzeConfig, rawInputs []packageInput) (*irpb.Module, error) {
	if cfg.libName == "" || cfg.kotlinPackage == "" || cfg.runtimePackage == "" {
		return nil, fmt.Errorf("libName, kotlinPackage, and runtimePackage are required")
	}
	if len(rawInputs) == 0 {
		return nil, fmt.Errorf("at least one Go package is required")
	}

	inputs := slices.Clone(rawInputs)
	slices.SortFunc(inputs, func(a, b packageInput) int {
		return cmp.Compare(a.pkg.Path(), b.pkg.Path())
	})

	seenNames := map[string]string{}
	for _, in := range inputs {
		if prev, dup := seenNames[in.pkg.Name()]; dup {
			return nil, fmt.Errorf(
				"duplicate Go package name %q (%s and %s) would collide in Kotlin package %s",
				in.pkg.Name(), prev, in.pkg.Path(), cfg.kotlinPackage,
			)
		}
		seenNames[in.pkg.Name()] = in.pkg.Path()
	}

	a := &analyzer{
		fset:      fset,
		cfg:       cfg,
		inputs:    inputs,
		anns:      map[string]*pkgAnnotations{},
		typeKinds: map[typeKey]symbolKind{},
		ifaces:    map[typeKey]*irpb.Interface{},
		records:   map[typeKey]*irpb.Record{},
	}
	return a.run()
}

func marshalDeterministicIR(mod *irpb.Module) ([]byte, error) {
	return proto.MarshalOptions{Deterministic: true}.Marshal(mod)
}

func (a *analyzer) run() (*irpb.Module, error) {
	if err := a.collectSymbols(); err != nil {
		return nil, err
	}

	mod := &irpb.Module{
		LibName:        a.cfg.libName,
		KotlinPackage:  a.cfg.kotlinPackage,
		RuntimePackage: a.cfg.runtimePackage,
		Packages:       make([]*irpb.Package, 0, len(a.inputs)),
	}

	for _, in := range a.inputs {
		irPkg, err := a.buildPackage(in)
		if err != nil {
			return nil, err
		}
		mod.Packages = append(mod.Packages, irPkg)
	}

	if err := a.checkRecordCycles(); err != nil {
		return nil, err
	}
	a.propagateInterfaceDirections(mod)
	assignMethodIDs(mod)
	return mod, nil
}

func (a *analyzer) collectSymbols() error {
	for _, in := range a.inputs {
		ann, err := parsePackageAnnotations(a.fset, in.files)
		if err != nil {
			return err
		}
		a.anns[in.pkg.Path()] = ann

		typeNames := sortedKeys(ann.types)
		for _, name := range typeNames {
			meta := ann.types[name]
			obj := in.pkg.Scope().Lookup(name)
			if obj == nil {
				return fmt.Errorf("%s: annotated type %s.%s not found in compiled package", a.fset.Position(meta.pos), in.pkg.Path(), name)
			}
			tn, ok := obj.(*types.TypeName)
			if !ok {
				return fmt.Errorf("%s: %s.%s is not a type", a.fset.Position(meta.pos), in.pkg.Path(), name)
			}
			if tn.IsAlias() {
				return fmt.Errorf("%s: type alias %s.%s cannot be annotated with //gobind:%s", a.fset.Position(meta.pos), in.pkg.Path(), name, kindName(meta.kind))
			}
			named, ok := tn.Type().(*types.Named)
			if !ok {
				return fmt.Errorf("%s: type %s.%s is not a named type", a.fset.Position(meta.pos), in.pkg.Path(), name)
			}
			if named.TypeParams().Len() > 0 {
				return fmt.Errorf("%s: generic type %s.%s is not supported by gobind", a.fset.Position(meta.pos), in.pkg.Path(), name)
			}
			if err := validateTypeKind(a.fset.Position(meta.pos), in.pkg.Path(), name, meta.kind, named.Underlying()); err != nil {
				return err
			}
			a.typeKinds[typeKey{importPath: in.pkg.Path(), name: name}] = meta.kind
		}

		for mk, pos := range ann.allDirects {
			if a.typeKinds[typeKey{importPath: in.pkg.Path(), name: mk.recvType}] != kindObject {
				return fmt.Errorf(
					"%s: //gobind:direct on method %s.%s requires %s to be annotated with //gobind:object",
					a.fset.Position(pos), mk.recvType, mk.method, mk.recvType,
				)
			}
		}
	}
	return nil
}

func validateTypeKind(pos token.Position, pkgPath, name string, kind symbolKind, underlying types.Type) error {
	switch kind {
	case kindExport:
		if _, ok := underlying.(*types.Interface); !ok {
			return fmt.Errorf("%s: //gobind:export on type %s.%s is only valid for interfaces", pos, pkgPath, name)
		}
	case kindObject, kindRecord:
		if _, ok := underlying.(*types.Struct); !ok {
			return fmt.Errorf("%s: //gobind:%s on type %s.%s is only valid for structs", pos, kindName(kind), pkgPath, name)
		}
	default:
		return fmt.Errorf("%s: unexpected kind %d for %s.%s", pos, kind, pkgPath, name)
	}
	return nil
}

func (a *analyzer) buildPackage(in packageInput) (*irpb.Package, error) {
	ann := a.anns[in.pkg.Path()]
	irPkg := &irpb.Package{
		GoName:        in.pkg.Name(),
		GoImportPath:  in.pkg.Path(),
		KotlinPackage: a.cfg.kotlinPackage + "." + in.pkg.Name(),
	}

	for _, name := range sortedKeys(ann.types) {
		meta := ann.types[name]
		named := in.pkg.Scope().Lookup(name).(*types.TypeName).Type().(*types.Named)
		key := typeKey{importPath: in.pkg.Path(), name: name}

		switch meta.kind {
		case kindRecord:
			rec, err := a.buildRecord(in.pkg.Path(), name, meta, named.Underlying().(*types.Struct), ann)
			if err != nil {
				return nil, err
			}
			irPkg.Records = append(irPkg.Records, rec)
			a.records[key] = rec
		case kindObject:
			handle, err := a.buildHandle(in.pkg.Path(), name, meta, named, ann)
			if err != nil {
				return nil, err
			}
			irPkg.Handles = append(irPkg.Handles, handle)
		case kindExport:
			iface, err := a.buildInterface(in.pkg.Path(), name, meta, named.Underlying().(*types.Interface), ann)
			if err != nil {
				return nil, err
			}
			irPkg.Interfaces = append(irPkg.Interfaces, iface)
			a.ifaces[key] = iface
		}
	}

	for _, name := range sortedKeys(ann.funcs) {
		meta := ann.funcs[name]
		obj := in.pkg.Scope().Lookup(name)
		if obj == nil {
			return nil, fmt.Errorf("%s: annotated function %s.%s not found in compiled package", a.fset.Position(meta.pos), in.pkg.Path(), name)
		}
		fnObj, ok := obj.(*types.Func)
		if !ok {
			return nil, fmt.Errorf("%s: %s.%s is not a function", a.fset.Position(meta.pos), in.pkg.Path(), name)
		}
		sig := fnObj.Type().(*types.Signature)
		fn, err := a.buildFunction(in.pkg.Path()+"."+name, name, meta.doc, sig, meta.directParams, true)
		if err != nil {
			return nil, err
		}
		irPkg.Functions = append(irPkg.Functions, fn)
	}

	return irPkg, nil
}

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
		case *irpb.TypeRef_Primitive, *irpb.TypeRef_Record:
		default:
			return nil, fmt.Errorf("record %s.%s field %s must be a primitive or //gobind:record", pkgPath, name, f.Name())
		}
		rec.Fields = append(rec.Fields, &irpb.Field{
			GoName:     f.Name(),
			KotlinName: goToKotlinIdent(f.Name()),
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
		var directParams []string
		if mm, ok := ann.methods[methodKey{recvType: name, method: m.Name()}]; ok {
			doc = mm.doc
			directParams = mm.directParams
		}
		sig := m.Type().(*types.Signature)
		fn, err := a.buildFunction(fmt.Sprintf("%s.%s.%s", pkgPath, name, m.Name()), m.Name(), doc, sig, directParams, true)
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
		fn, err := a.buildFunction(fmt.Sprintf("%s.%s.%s", pkgPath, name, m.Name()), m.Name(), doc, sig, nil, false)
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
	directParams []string,
	allowDirect bool,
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

	directSet := map[string]bool{}
	for _, p := range directParams {
		if !allowDirect {
			return nil, fmt.Errorf("%s: //gobind:direct is not allowed on interface methods", desc)
		}
		if hasContext {
			return nil, fmt.Errorf("%s: //gobind:direct is forbidden on context.Context async function (param %q)", desc, p)
		}
		if directSet[p] {
			return nil, fmt.Errorf("%s: duplicate //gobind:direct for param %q", desc, p)
		}
		directSet[p] = true
	}

	fn := &irpb.Function{
		GoName:     goName,
		KotlinName: goToKotlinIdent(goName),
		Doc:        doc,
		HasContext: hasContext,
		Params:     make([]*irpb.Param, 0, params.Len()-startIdx),
	}

	usedDirect := map[string]bool{}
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
		isDirect := directSet[p.Name()]
		if isDirect {
			if prim, ok := ref.Kind.(*irpb.TypeRef_Primitive); !ok || prim.Primitive != irpb.Primitive_BYTES {
				return nil, fmt.Errorf("%s: //gobind:direct param %q must have type []byte", desc, p.Name())
			}
			usedDirect[p.Name()] = true
		}
		fn.Params = append(fn.Params, &irpb.Param{
			GoName:       pGoName,
			KotlinName:   goToKotlinIdent(pGoName),
			Type:         ref,
			DirectBuffer: isDirect,
		})
	}
	for p := range directSet {
		if !usedDirect[p] {
			return nil, fmt.Errorf("%s: //gobind:direct references unknown parameter %q", desc, p)
		}
	}

	results := sig.Results()
	switch results.Len() {
	case 0:
	case 1:
		r0 := results.At(0).Type()
		if isErrorType(r0) {
			fn.ReturnsError = true
		} else {
			ref, err := a.resolveTypeRef(desc+" return value", r0)
			if err != nil {
				return nil, err
			}
			fn.ReturnType = ref
		}
	case 2:
		r0 := results.At(0).Type()
		r1 := results.At(1).Type()
		if !isErrorType(r1) {
			return nil, fmt.Errorf("%s: second return value must be error, got %s", desc, r1)
		}
		if isErrorType(r0) {
			return nil, fmt.Errorf("%s: first return value cannot be error", desc)
		}
		ref, err := a.resolveTypeRef(desc+" return value", r0)
		if err != nil {
			return nil, err
		}
		fn.ReturnType = ref
		fn.ReturnsError = true
	default:
		return nil, fmt.Errorf("%s: at most 2 return values (T, error) are supported, got %d", desc, results.Len())
	}

	if hasContext && !fn.ReturnsError {
		return nil, fmt.Errorf("%s: context.Context function must return error to propagate cancellation", desc)
	}
	return fn, nil
}

func (a *analyzer) resolveTypeRef(desc string, t types.Type) (*irpb.TypeRef, error) {
	if isByteSlice(t) {
		return &irpb.TypeRef{Kind: &irpb.TypeRef_Primitive{Primitive: irpb.Primitive_BYTES}}, nil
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

func (a *analyzer) checkRecordCycles() error {
	const (
		unvisited = 0
		visiting  = 1
		visited   = 2
	)
	state := map[typeKey]int{}
	var visit func(key typeKey) error
	visit = func(key typeKey) error {
		switch state[key] {
		case visiting:
			return fmt.Errorf("cyclic //gobind:record definition involving %s.%s", key.importPath, key.name)
		case visited:
			return nil
		}
		state[key] = visiting
		rec := a.records[key]
		for _, f := range rec.Fields {
			if sub, ok := f.Type.Kind.(*irpb.TypeRef_Record); ok {
				next := typeKey{importPath: sub.Record.GoImportPath, name: sub.Record.GoName}
				if err := visit(next); err != nil {
					return err
				}
			}
		}
		state[key] = visited
		return nil
	}

	keys := make([]typeKey, 0, len(a.records))
	for k := range a.records {
		keys = append(keys, k)
	}
	slices.SortFunc(keys, compareTypeKey)
	for _, k := range keys {
		if err := visit(k); err != nil {
			return err
		}
	}
	return nil
}

func (a *analyzer) propagateInterfaceDirections(mod *irpb.Module) {
	mark := func(tn *irpb.TypeName, ktToGo, goToKt bool) bool {
		iface := a.ifaces[typeKey{importPath: tn.GoImportPath, name: tn.GoName}]
		changed := false
		if ktToGo && !iface.UsedKotlinToGo {
			iface.UsedKotlinToGo = true
			changed = true
		}
		if goToKt && !iface.UsedGoToKotlin {
			iface.UsedGoToKotlin = true
			changed = true
		}
		return changed
	}

	seedFromKotlinCallable := func(fn *irpb.Function) {
		for _, p := range fn.Params {
			if ref, ok := p.Type.Kind.(*irpb.TypeRef_Iface); ok {
				mark(ref.Iface, true, false)
			}
		}
		if fn.ReturnType != nil {
			if ref, ok := fn.ReturnType.Kind.(*irpb.TypeRef_Iface); ok {
				mark(ref.Iface, false, true)
			}
		}
	}

	for _, pkg := range mod.Packages {
		for _, fn := range pkg.Functions {
			seedFromKotlinCallable(fn)
		}
		for _, h := range pkg.Handles {
			for _, m := range h.Methods {
				seedFromKotlinCallable(m)
			}
		}
	}

	for {
		changed := false
		for _, pkg := range mod.Packages {
			for _, iface := range pkg.Interfaces {
				if !iface.UsedKotlinToGo && !iface.UsedGoToKotlin {
					continue
				}
				for _, emb := range iface.Embedded {
					if mark(emb, iface.UsedKotlinToGo, iface.UsedGoToKotlin) {
						changed = true
					}
				}
				for _, m := range iface.Methods {
					// Interface method parameter flips direction (contravariant).
					for _, p := range m.Params {
						if ref, ok := p.Type.Kind.(*irpb.TypeRef_Iface); ok {
							if mark(ref.Iface, iface.UsedGoToKotlin, iface.UsedKotlinToGo) {
								changed = true
							}
						}
					}
					// Interface method return keeps direction (covariant).
					if m.ReturnType != nil {
						if ref, ok := m.ReturnType.Kind.(*irpb.TypeRef_Iface); ok {
							if mark(ref.Iface, iface.UsedKotlinToGo, iface.UsedGoToKotlin) {
								changed = true
							}
						}
					}
				}
			}
		}
		if !changed {
			break
		}
	}
}

func assignMethodIDs(mod *irpb.Module) {
	var nextID uint32 = 1
	for _, pkg := range mod.Packages {
		for _, fn := range pkg.Functions {
			fn.MethodId = nextID
			nextID++
		}
		for _, h := range pkg.Handles {
			for _, m := range h.Methods {
				m.MethodId = nextID
				nextID++
			}
		}
		for _, iface := range pkg.Interfaces {
			for _, m := range iface.Methods {
				m.MethodId = nextID
				nextID++
			}
		}
	}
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

func compareTypeKey(a, b typeKey) int {
	if c := cmp.Compare(a.importPath, b.importPath); c != 0 {
		return c
	}
	return cmp.Compare(a.name, b.name)
}
