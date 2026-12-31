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

		for _, mk := range sortedMethodKeys(ann.methods) {
			meta := ann.methods[mk]
			if meta.empty() {
				continue
			}
			if a.typeKinds[typeKey{importPath: in.pkg.Path(), name: mk.recvType}] != kindObject {
				return fmt.Errorf(
					"%s: %s on method %s.%s requires %s to be annotated with //gobind:object",
					a.fset.Position(meta.pos), meta.firstDirective(), mk.recvType, mk.method, mk.recvType,
				)
			}
		}
	}
	return nil
}

func sortedMethodKeys(m map[methodKey]*declMeta) []methodKey {
	keys := make([]methodKey, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	slices.SortFunc(keys, func(a, b methodKey) int {
		if c := cmp.Compare(a.recvType, b.recvType); c != 0 {
			return c
		}
		return cmp.Compare(a.method, b.method)
	})
	return keys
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

		switch meta.kind {
		case kindRecord:
			rec, err := a.buildRecord(in.pkg.Path(), name, meta, named.Underlying().(*types.Struct), ann)
			if err != nil {
				return nil, err
			}
			irPkg.Records = append(irPkg.Records, rec)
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
			a.ifaces[typeKey{importPath: in.pkg.Path(), name: name}] = iface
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
		fn, err := a.buildFunction(in.pkg.Path()+"."+name, name, meta.doc, sig, meta.bufferDirectives, true)
		if err != nil {
			return nil, err
		}
		irPkg.Functions = append(irPkg.Functions, fn)
	}

	return irPkg, nil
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
