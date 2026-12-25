// Compares contract.ts with the samples the app wrote to contract.samples.ts, and names the type that differs.

type Values<Sent> = Sent extends unknown ? Sent[keyof Sent] : never;
type FieldOf<Sent, Field extends string> = Sent extends { [Name in Field]?: infer Value } ? Value : never;

/** The fields the app sends; the window only ever sends an `api_key`. */
type SentFields<Declared> = Exclude<keyof Declared & string, "api_key">;

/** The paths into `Declared` that no sample shows. A declared `null` or absent field may go unsent. */
type Unsent<Declared, Sent, Path extends string> = Declared extends null | undefined
  ? never
  : Declared extends boolean
    ? ([Extract<Sent, boolean>] extends [never] ? Path : never)
    : Declared extends string | number
      ? ([Extract<Sent, Declared>] extends [never] ? `${Path}: ${Declared}` : never)
      : [Extract<Sent, Declared>] extends [never]
        ? Path
        : Declared extends readonly (infer Item)[]
          ? Unsent<Item, Extract<Sent, readonly unknown[]>[number], `${Path}[]`>
          : string extends keyof Declared
            ? Unsent<Declared[keyof Declared], Values<Extract<Sent, Declared>>, `${Path}.*`>
            : { [Field in SentFields<Declared>]-?: Unsent<Declared[Field], FieldOf<Extract<Sent, Declared>, Field>, `${Path}.${Field}`> }[SentFields<Declared>];

/** `Name` when a sample is not the declared type, else the paths the app never sends. */
export type Mismatch<Name extends string, Declared, Sent> = [Sent] extends [Declared] ? Unsent<Declared, Sent, Name> : Name;

export type Matches<Found extends never> = Found;
