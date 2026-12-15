/* Shapes of the schema as the introspection query returns it (see INTROSPECTION_QUERY in app.ts). */

export type TypeKind =
  | "SCALAR"
  | "OBJECT"
  | "INTERFACE"
  | "UNION"
  | "ENUM"
  | "INPUT_OBJECT"
  | "LIST"
  | "NON_NULL";

/** A type reference: a named type, or a wrapper (`LIST`, `NON_NULL`) around another reference. */
export interface TypeRef {
  kind: TypeKind;
  name: string | null;
  ofType: TypeRef | null;
}

export interface InputValue {
  name: string;
  description?: string | null;
  type: TypeRef;
  defaultValue?: string | null;
}

export interface Field {
  name: string;
  description?: string | null;
  args?: InputValue[];
  type: TypeRef;
}

export interface EnumValue {
  name: string;
  description?: string | null;
}

export interface SchemaType {
  kind: TypeKind;
  name: string;
  description?: string | null;
  fields?: Field[] | null;
  inputFields?: InputValue[] | null;
  enumValues?: EnumValue[] | null;
  possibleTypes?: { name: string }[] | null;
}

export type TypeMap = Map<string, SchemaType>;

/** The root type names for each operation kind; null when the schema has no such root. */
export interface Roots {
  query: string | null;
  mutation: string | null;
  subscription: string | null;
}

export type OperationKind = "query" | "mutation" | "subscription";

/** The `data` of INTROSPECTION_QUERY (app.ts) and the errors that can come with it. */
export interface IntrospectionResult {
  data?: {
    __schema: {
      queryType: { name: string } | null;
      mutationType: { name: string } | null;
      subscriptionType: { name: string } | null;
      types: SchemaType[];
    };
  } | null;
  errors?: { message: string }[];
}
